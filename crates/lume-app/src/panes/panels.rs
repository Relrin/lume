//! Where the panels of plugins are, kept by the application rather than by a workspace.
//!
//! A window's panels are written in the file of the workspace that holds the layout,
//! but which workspace that is changes: the application can be started on another
//! one, and coming back from a server's layout loads a workspace's file whole. A
//! panel the user had open, or had put away, would then be as it was in some older
//! file, and a panel whose side is folded away never starts the plugin that could
//! open it again. So the panels of plugins are also kept apart, in the application's
//! own state, and laid over every layout that is loaded.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lume_layout::{Area, Intent, PanelContent, PanelId, Window, Workspace};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The file, in the state folder.
const FILE_NAME: &str = "panels.json";

/// The sides a plugin's panel can be at.
const SIDES: [Area; 3] = [Area::Left, Area::Right, Area::Bottom];

/// What is kept of one plugin's panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Kept {
    pub plugin: String,
    pub view: String,
    pub area: Area,
    /// Whether its side is open.
    pub shown: bool,
    /// How far its side reaches into the window.
    pub size: u16,
    /// What its view asked to have kept.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub state: Value,
}

/// What is kept of the panels of plugins.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Panels {
    /// The panels the windows have, by id.
    #[serde(default)]
    pub panels: BTreeMap<String, Kept>,
    /// Where plugins placed their panels: at a side, or `None` where they put them
    /// away.
    #[serde(default)]
    pub placed: BTreeMap<String, Option<Area>>,
}

pub(crate) fn file(state: &Path) -> PathBuf {
    state.join(FILE_NAME)
}

/// What the file says, or nothing kept if it is not there or cannot be read.
pub(crate) fn read(state: &Path) -> Panels {
    std::fs::read_to_string(file(state))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Writes `panels` to the file, through a file beside it so that the file is never
/// half written.
pub(crate) fn write(state: &Path, panels: &Panels) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(panels).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(state)?;
    let path = file(state);
    let partial = path.with_extension("json.partial");
    std::fs::write(&partial, text)?;
    std::fs::rename(&partial, &path)
}

/// The plugin panels a window has, each with the side it is at.
fn plugin_panels(window: &Window) -> impl Iterator<Item = (Area, &lume_layout::Panel)> {
    SIDES.into_iter().flat_map(move |side| {
        window
            .dock
            .area(side)
            .panels
            .iter()
            .filter(|panel| matches!(panel.content, PanelContent::PluginView { .. }))
            .map(move |panel| (side, panel))
    })
}

/// The panels of plugins as the windows have them, taken from the window the user
/// works in first: a panel any window has is kept as the first of them that has it
/// shows it. A panel no window has is not kept.
pub(crate) fn taken(workspace: &Workspace) -> BTreeMap<String, Kept> {
    let mut windows: Vec<&Window> = workspace.windows.iter().collect();
    windows.sort_by_key(|window| Some(window.id) != workspace.focused_window);
    let mut kept = BTreeMap::new();
    for window in windows {
        for (side, panel) in plugin_panels(window) {
            let PanelContent::PluginView {
                plugin,
                view,
                state,
            } = &panel.content
            else {
                continue;
            };
            let area = window.dock.area(side);
            kept.entry(panel.id.to_string()).or_insert_with(|| Kept {
                plugin: plugin.clone(),
                view: view.clone(),
                area: side,
                shown: !area.collapsed,
                size: area.size,
                state: state.clone(),
            });
        }
    }
    kept
}

/// What makes `workspace` have the panels that were kept: in each window, a panel it
/// lacks is put at its side with what its view kept, the side made as wide as it was
/// if the panel is the first there; a side that holds a kept panel is opened or
/// folded away as it was. Panels the windows have that were not kept are left alone.
pub(crate) fn restoring(workspace: &Workspace, kept: &BTreeMap<String, Kept>) -> Vec<Intent> {
    let mut intents = Vec::new();
    for window in &workspace.windows {
        // How each side is to be left: shown or folded, as its kept panels say.
        let mut sides: BTreeMap<u8, (Area, bool)> = BTreeMap::new();
        let mut filled: Vec<Area> = Vec::new();
        for (id, panel) in kept {
            let Ok(panel_id) = PanelId::new(id) else {
                continue;
            };
            let have = plugin_panels(window)
                .find(|(_, found)| found.id == panel_id)
                .map(|(side, _)| side);
            let side = match have {
                Some(side) => side,
                None => {
                    let area = window.dock.area(panel.area);
                    let first = area.panels.is_empty() && !filled.contains(&panel.area);
                    if first && area.size != panel.size {
                        intents.push(Intent::PanelResize {
                            window: window.id,
                            area: panel.area,
                            size: panel.size,
                        });
                    }
                    let index = u32::try_from(area.panels.len()).unwrap_or(u32::MAX);
                    intents.push(Intent::PanelSet {
                        window: window.id,
                        panel: panel_id,
                        content: PanelContent::PluginView {
                            plugin: panel.plugin.clone(),
                            view: panel.view.clone(),
                            state: panel.state.clone(),
                        },
                        area: Some(panel.area),
                        index,
                    });
                    filled.push(panel.area);
                    panel.area
                }
            };
            // A side with one kept panel shown is shown.
            let entry = sides.entry(side_key(side)).or_insert((side, false));
            entry.1 |= panel.shown;
        }
        for (side, shown) in sides.into_values() {
            if window.dock.area(side).collapsed == shown {
                intents.push(Intent::PanelToggle {
                    window: window.id,
                    area: side,
                    on: Some(shown),
                });
            }
        }
    }
    intents
}

fn side_key(side: Area) -> u8 {
    match side {
        Area::Top => 0,
        Area::Left => 1,
        Area::Right => 2,
        Area::Bottom => 3,
    }
}

#[cfg(test)]
mod tests {
    use lume_layout::{NewContent, apply};
    use serde_json::json;

    use super::*;

    fn one_window() -> Workspace {
        let mut workspace = Workspace::new(lume_layout::WorkspaceId::new(1).unwrap(), "default");
        apply(
            &mut workspace,
            Intent::WindowNew {
                content: NewContent::Terminal(lume_layout::SpawnRequest::default()),
                bounds: None,
            },
            None,
        )
        .unwrap();
        workspace
    }

    fn sidebar(workspace: &mut Workspace, area: Area, state: Value) {
        let window = workspace.windows[0].id;
        apply(
            workspace,
            Intent::PanelSet {
                window,
                panel: PanelId::new("acme.side.bar").unwrap(),
                content: PanelContent::PluginView {
                    plugin: "acme.side".to_owned(),
                    view: "bar".to_owned(),
                    state,
                },
                area: Some(area),
                index: 0,
            },
            None,
        )
        .unwrap();
    }

    fn run(workspace: &mut Workspace, kept: &BTreeMap<String, Kept>) {
        for intent in restoring(&workspace.clone(), kept) {
            apply(workspace, intent, None).unwrap();
        }
    }

    #[test]
    fn a_panel_a_workspace_lacks_is_put_back_as_it_was() {
        let mut before = one_window();
        sidebar(&mut before, Area::Left, json!({ "tab": "agents" }));
        let window = before.windows[0].id;
        apply(
            &mut before,
            Intent::PanelResize {
                window,
                area: Area::Left,
                size: 346,
            },
            None,
        )
        .unwrap();
        let kept = taken(&before);
        assert_eq!(kept["acme.side.bar"].size, 346);
        assert!(kept["acme.side.bar"].shown);

        // Another workspace's file, written before the panel was there.
        let mut other = one_window();
        run(&mut other, &kept);
        assert_eq!(taken(&other), kept);
        // Nothing more to do once it is there.
        assert!(restoring(&other, &kept).is_empty());
    }

    #[test]
    fn a_panel_put_away_stays_put_away_and_one_shown_is_shown() {
        let mut before = one_window();
        sidebar(&mut before, Area::Right, Value::Null);
        let window = before.windows[0].id;
        apply(
            &mut before,
            Intent::PanelToggle {
                window,
                area: Area::Right,
                on: Some(false),
            },
            None,
        )
        .unwrap();
        let folded = taken(&before);
        assert!(!folded["acme.side.bar"].shown);

        // A file where it is shown is folded as it was left.
        let mut shown = one_window();
        sidebar(&mut shown, Area::Right, Value::Null);
        run(&mut shown, &folded);
        assert!(shown.windows[0].dock.right.collapsed);

        // And one where it is folded is opened, when it was left open.
        let open: BTreeMap<String, Kept> = taken(&shown)
            .into_iter()
            .map(|(id, kept)| {
                (
                    id,
                    Kept {
                        shown: true,
                        ..kept
                    },
                )
            })
            .collect();
        run(&mut shown, &open);
        assert!(!shown.windows[0].dock.right.collapsed);
    }

    #[test]
    fn panels_that_were_not_kept_are_left_alone_and_the_file_reads_back() {
        let mut workspace = one_window();
        sidebar(&mut workspace, Area::Left, Value::Null);
        assert!(restoring(&workspace, &BTreeMap::new()).is_empty());

        let dir = crate::testing::TempDir::new("panels-file");
        let state = dir.dirs().state;
        assert_eq!(read(&state), Panels::default());
        let panels = Panels {
            panels: taken(&workspace),
            placed: BTreeMap::from([("acme.side.bar".to_owned(), Some(Area::Right))]),
        };
        write(&state, &panels).unwrap();
        assert_eq!(read(&state), panels);
    }
}
