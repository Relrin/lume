//! What the application is made of once it shows terminals, in one place: its state,
//! its panes, its configuration, its commands and its windows.
//!
//! The commands a page may call and the control endpoint both act through this, so a
//! command run from a key and the same command run from the command line take one
//! path.

use std::sync::Arc;
use std::time::Duration;

use lume_layout::{Area, Intent, NewContent, PaneId, SpawnRequest, WindowId};
use lume_proto::app::{AppReplyBody, PageRequestBody};
use lume_session::Launcher;
use serde_json::Value;

use crate::builtins;
use crate::configsvc::ConfigService;
use crate::control::Shell;
use crate::error::CommandError;
use crate::panes::Panes;
use crate::plugins::Plugins;
use crate::registry::{Registry, Runs};
use crate::rex;
use crate::state::AppState;
use crate::tuning::PAGE_ANSWER_TIMEOUT;
use crate::window::label_of;
use crate::workspaces::Find;

/// Who asked for a command to be run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asker {
    /// The page of the window the command is to run in.
    Page,
    /// Something outside the window: the command line.
    Outside,
}

/// The parts of an application that shows terminals.
pub struct Services {
    pub state: Arc<AppState>,
    pub panes: Arc<Panes>,
    pub config: Arc<ConfigService>,
    pub registry: Arc<Registry>,
    pub shell: Arc<dyn Shell>,
    pub plugins: Arc<Plugins>,
    /// The Rex servers whose sessions can be shown.
    pub rex: Arc<rex::Hosts>,
}

/// The session of a pane that runs `exec`: a program and its arguments.
pub fn exec_request(exec: &[String], cwd: Option<String>) -> Option<SpawnRequest> {
    let (program, args) = exec.split_first()?;
    Some(SpawnRequest {
        launcher: Some(Launcher::Shell {
            program: program.clone(),
            args: args.to_vec(),
            login: false,
        }),
        cwd,
        ..SpawnRequest::default()
    })
}

impl Services {
    /// Shows a plugin's panel in a window, putting it in the dock area its manifest
    /// names the first time; or takes it out of the window.
    async fn plugin_panel(
        &self,
        window: WindowId,
        show: bool,
        args: &Value,
    ) -> Result<(), CommandError> {
        let id = args
            .get("panel")
            .and_then(Value::as_str)
            .ok_or_else(|| CommandError::bad_request("which panel is not said"))?;
        if !show {
            return self.panes.close_panel(window, id).await;
        }
        let panel = self.plugins.panel(id).ok_or_else(|| {
            CommandError::not_found(format!("no plugin that can be used adds the panel {id}"))
        })?;
        // Where it was placed, if it was; else where its manifest puts it.
        let area = match self.panes.placed_panel(&panel.id) {
            Some(Some(area)) => area,
            _ => match panel.area.as_str() {
                "left" => Area::Left,
                "bottom" => Area::Bottom,
                _ => Area::Right,
            },
        };
        self.panes
            .show_plugin_panel(
                window,
                &panel.id,
                &panel.plugin,
                &panel.view,
                area,
                panel.width,
            )
            .await
    }

    /// Does what starting the application again asks for: its window comes to the
    /// front, the workspace named is put on show, begun if there is none of that
    /// name, and the program named is run in a new tab. Returns the pane the program
    /// runs in. `page_wait` is how long a window that has only just been opened is
    /// given to load its page, which says how large the tab's pane will be.
    pub async fn launch(
        &self,
        workspace: Option<&str>,
        exec: &[String],
        cwd: Option<String>,
        page_wait: Duration,
    ) -> Result<Option<PaneId>, CommandError> {
        if let Some(name) = workspace {
            self.panes.switch(name, Find::Either).await?;
        }
        self.shell.activate();
        let Some(request) = exec_request(exec, cwd) else {
            return Ok(None);
        };
        let window = self.panes.focused_window().ok_or_else(|| {
            CommandError::new(
                lume_proto::app::codes::NO_WINDOW,
                "the application has no window to open a tab in",
            )
        })?;
        let label = label_of(window);
        self.state
            .soon(page_wait, |state| state.page_of(&label))
            .await;
        let applied = self
            .panes
            .apply(Intent::TabNew {
                window,
                content: NewContent::Terminal(request),
                index: None,
                activate: true,
                group: None,
            })
            .await?;
        Ok(applied.created.pane)
    }

    /// Runs a command in a window.
    ///
    /// A command that runs in the application is carried out here. One that runs in a
    /// page is passed to the window's page, unless it was the page that asked: a page
    /// runs its own commands itself, and one that asks the application to has made a
    /// mistake.
    pub async fn run_command(
        &self,
        window: WindowId,
        id: &str,
        args: &Value,
        asker: Asker,
    ) -> Result<(), CommandError> {
        let spec = self
            .registry
            .get(id)
            .ok_or_else(|| CommandError::not_found(format!("there is no command called `{id}`")))?;
        if id == "lume.panel.expand" {
            let panel = args
                .get("panel")
                .and_then(Value::as_str)
                .ok_or_else(|| CommandError::bad_request("which panel is not said"))?;
            let path: Vec<String> = args
                .get("path")
                .and_then(Value::as_array)
                .map(|path| {
                    path.iter()
                        .filter_map(|id| id.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            return self.plugins.expand(panel, path).await;
        }
        if id.starts_with(rex::commands::PREFIX) {
            return rex::commands::run(self, window, id, args, asker).await;
        }
        if id == "lume.panel.toggle"
            && let Some(panel) = args.get("panel").and_then(Value::as_str)
        {
            // A panel that is in the window has its side folded away or opened; one that
            // is not is shown.
            if self.panes.toggle_panel(window, panel).await? {
                return Ok(());
            }
            return self.plugin_panel(window, true, args).await;
        }
        if id == "lume.panel.place" {
            let panel = args
                .get("panel")
                .and_then(Value::as_str)
                .ok_or_else(|| CommandError::bad_request("which panel is not said"))?;
            let area = match args.get("area").and_then(Value::as_str) {
                Some("left") => Some(Area::Left),
                Some("right") => Some(Area::Right),
                Some("bottom") => Some(Area::Bottom),
                Some("hidden") => None,
                _ => {
                    return Err(CommandError::bad_request(
                        "a panel is placed left, right, bottom or hidden",
                    ));
                }
            };
            let Some(found) = self.plugins.panel(panel) else {
                return Err(CommandError::not_found(format!(
                    "no plugin that can be used adds the panel {panel}"
                )));
            };
            // A plugin may move its panel without opening it, as it does when it starts.
            let open = args.get("open").and_then(Value::as_bool).unwrap_or(true);
            return self.panes.place_panel(panel, area, found.width, open).await;
        }
        if matches!(id, "lume.panel.show" | "lume.panel.close") {
            return self
                .plugin_panel(window, id == "lume.panel.show", args)
                .await;
        }
        if id == "lume.app.open" {
            return self.plugins.open_target(window, args).await;
        }
        if id == "lume.view.inspect" {
            // Only where a plugin is being worked on: the tools show the whole window.
            if !self.plugins.any_linked() {
                return Err(CommandError::new(
                    "failed",
                    "no plugin is linked; link the folder of the one you are working on \
                     with `lume plugin link <folder>`",
                ));
            }
            return if self.shell.inspect(window) {
                Ok(())
            } else {
                Err(CommandError::new(
                    "failed",
                    "this build has no developer tools",
                ))
            };
        }
        if id == "lume.view.open" {
            let text = |key: &str| {
                args.get(key).and_then(Value::as_str).ok_or_else(|| {
                    CommandError::bad_request(format!("the view's `{key}` is not said"))
                })
            };
            let options = lume_plugin_api::types::OpenViewOptions {
                state: args.get("state").cloned(),
                place: args
                    .get("place")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|_| {
                        CommandError::bad_request("a view opens in a tab, right, down or float")
                    })?,
                title: args.get("title").and_then(Value::as_str).map(str::to_owned),
                reuse: args.get("reuse").and_then(Value::as_bool).unwrap_or(false),
            };
            return self
                .plugins
                .open_view(Some(window), text("plugin")?, text("view")?, options)
                .await
                .map(drop);
        }
        match (spec.runs, asker) {
            (Runs::Core, _) => {
                let context = builtins::Context {
                    panes: &self.panes,
                    config: &self.config,
                    shell: self.shell.as_ref(),
                    window,
                    asker,
                };
                builtins::run(&context, id, args).await
            }
            (Runs::Plugin, _) => self.plugins.run_command(id, args).await,
            (Runs::Page, Asker::Page) => Err(CommandError::bad_request(format!(
                "`{id}` is carried out in the page"
            ))),
            (Runs::Page, Asker::Outside) => {
                let page = self.state.page_of(&label_of(window)).ok_or_else(|| {
                    CommandError::new(
                        lume_proto::app::codes::NO_WINDOW,
                        format!("window {window} has no page that could run the command"),
                    )
                })?;
                let request = PageRequestBody::Command {
                    id: id.to_owned(),
                    args: args.clone(),
                };
                match page.ask(request, PAGE_ANSWER_TIMEOUT).await? {
                    AppReplyBody::Ran { .. } => Ok(()),
                    _ => Err(CommandError::internal(
                        "the page gave an answer that does not fit a command",
                    )),
                }
            }
        }
    }
}
