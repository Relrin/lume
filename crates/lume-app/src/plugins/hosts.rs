//! The machines sessions can be on, as plugins see them, and the workspaces there are:
//! what `hosts.list` and `workspace.list` give, and the events that say they changed.
//!
//! This machine comes first, then the Rex servers the user added, then the distributions
//! of WSL the profiles start, a session there or not, and the machines sessions reached
//! over SSH. A plugin with `hosts.show` may put a server's
//! session on show, as choosing it in the title bar does, and connect again to one that
//! is not connected, while a window of Lume has the keyboard.

use std::sync::{Arc, PoisonError};

use lume_plugin::permissions::Kind;
use lume_plugin_api::types::{
    FocusedPane, HostEntry, HostKind, HostSession, HostState, HostsConnect, HostsShow, MachineKind,
    Topic,
};
use lume_plugin_api::{ApiError, ErrorCode};
use lume_plugin_runtime::Plugin;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use super::calls::{from_command, workspaces_of_panes};
use super::{Plugins, allows, api_error};
use crate::services::Services;
use lume_layout::WindowId;

/// What this machine is called among the hosts.
const LOCAL_ID: &str = "local";
const LOCAL_LABEL: &str = "This PC";

impl Plugins {
    /// The hosts there are, as a plugin is given them.
    pub(super) fn hosts_list(&self) -> Vec<HostEntry> {
        let mut hosts = vec![HostEntry {
            id: LOCAL_ID.to_owned(),
            label: LOCAL_LABEL.to_owned(),
            kind: HostKind::Local,
            state: HostState::Connected,
            latency_ms: None,
            reason: None,
            sessions: None,
        }];
        let Some(services) = self.services() else {
            return hosts;
        };
        let servers = services.rex.view();
        if let Some(listed) = servers["hosts"].as_array() {
            hosts.extend(listed.iter().filter_map(server_entry));
        }
        // A distribution is listed while no session is there too, as one nothing is
        // connected to.
        let used = self.state.machines_in_use();
        let mut elsewhere: Vec<HostEntry> = self
            .state
            .machines()
            .into_values()
            .filter_map(|machine| {
                let state = if used.contains_key(&machine.id) {
                    HostState::Connected
                } else {
                    HostState::Idle
                };
                let kind = match machine.kind {
                    MachineKind::Ssh => HostKind::Ssh,
                    MachineKind::Wsl => HostKind::Wsl,
                    // A server is listed from what the user added.
                    MachineKind::Rex => return None,
                };
                Some(HostEntry {
                    id: machine.id,
                    label: machine.label,
                    kind,
                    state,
                    latency_ms: None,
                    reason: None,
                    sessions: None,
                })
            })
            .collect();
        elsewhere.sort_by_key(|host| host.label.to_lowercase());
        hosts.extend(elsewhere);
        hosts
    }

    /// Puts a session of a Rex server on show for a plugin, as the user would by
    /// choosing it, in the window they work in. Refused while no window of Lume has the
    /// keyboard: the plugin acts for the user, who is there.
    pub(super) async fn show_host(&self, local: &str, asked: HostsShow) -> Result<(), ApiError> {
        let services = self
            .services()
            .ok_or_else(|| api_error(ErrorCode::Failed, "the application is closing"))?;
        let window = working_window(
            &services,
            "a session is put on show only while a window of Lume has the keyboard",
        )?;
        let known = self
            .hosts_list()
            .into_iter()
            .any(|host| host.kind == HostKind::Rex && host.id == asked.host);
        if !known {
            return Err(api_error(
                ErrorCode::NotFound,
                format!("there is no Rex server `{}`", asked.host),
            ));
        }
        tracing::info!(plugin = local, host = %asked.host, "a plugin puts a server's session on show");
        let done = match asked.session.as_deref() {
            Some(session) => {
                services
                    .rex
                    .open(&asked.host, Some(session), false, Some(window))
                    .await
            }
            None => {
                services
                    .rex
                    .new_session(&asked.host, None, false, Some(window))
                    .await
            }
        };
        done.map_err(from_command)
    }

    /// Begins a connection to a Rex server that has none, for a plugin, as the user
    /// would by retrying it. It is not waited for: how the server stands is told as it
    /// changes. A connection that would not be encrypted is the user's alone to agree to.
    pub(super) fn connect_host(&self, local: &str, asked: &HostsConnect) -> Result<(), ApiError> {
        let services = self
            .services()
            .ok_or_else(|| api_error(ErrorCode::Failed, "the application is closing"))?;
        let servers = services.rex.view();
        let server = servers["hosts"]
            .as_array()
            .and_then(|listed| {
                listed.iter().find(|server| {
                    server["id"].as_str() == Some(asked.host.as_str())
                        && server_entry(server).is_some()
                })
            })
            .ok_or_else(|| {
                api_error(
                    ErrorCode::NotFound,
                    format!("there is no Rex server `{}`", asked.host),
                )
            })?;
        let window = working_window(
            &services,
            "a server is connected to only while a window of Lume has the keyboard",
        )?;
        if server["state"]["code"].as_str() == Some(UNENCRYPTED) {
            return Err(api_error(
                ErrorCode::Denied,
                "the connection would not be encrypted: only the user agrees to that, in the title bar",
            ));
        }
        tracing::info!(plugin = local, host = %asked.host, "a plugin connects to a server again");
        let rex = Arc::clone(&services.rex);
        let host = asked.host.clone();
        self.state.runtime().spawn(async move {
            // What goes wrong is the server's state, which the plugin is told of.
            let _ = rex.connect(&host, false, Some(window)).await;
        });
        Ok(())
    }

    /// The pane that has the keyboard in the window the user works in, as a plugin is
    /// given it.
    pub(super) fn focused_pane(&self) -> Option<FocusedPane> {
        let services = self.services()?;
        let panes = &services.panes;
        let pane = panes.working_pane()?;
        let workspace = workspaces_of_panes(&panes.workspace()).remove(&pane);
        Some(FocusedPane {
            pane: pane.to_string(),
            workspace,
            session: panes.session_of(pane).map(|key| key.session.to_string()),
        })
    }

    /// Tells plugins that listen for it which pane has the keyboard, if that is not
    /// what they were last told.
    pub(crate) fn tell_focus(&self) {
        if !self.anyone_listens(Topic::Focus) {
            return;
        }
        let Ok(now) = serde_json::to_value(self.focused_pane()) else {
            return;
        };
        if !changed(&self.told_focus, &now) {
            return;
        }
        for plugin in self.listening(Topic::Focus) {
            plugin.latest("focus", now.clone());
        }
    }

    /// Tells plugins that listen for it what the workspaces are, if that is not what
    /// they were last told.
    pub(crate) fn tell_workspaces(&self) {
        if !self.anyone_listens(Topic::Workspaces) {
            return;
        }
        let Ok(listed) = self.workspace_list() else {
            return;
        };
        let Ok(now) = serde_json::to_value(&listed) else {
            return;
        };
        if !changed(&self.told_workspaces, &now) {
            return;
        }
        for plugin in self.listening(Topic::Workspaces) {
            plugin.latest("workspaces", now.clone());
        }
    }

    /// Tells plugins that listen for it what the hosts are, if that is not what they
    /// were last told.
    pub(crate) fn tell_hosts(&self) {
        if !self.anyone_listens(Topic::Hosts) {
            return;
        }
        let Ok(now) = serde_json::to_value(self.hosts_list()) else {
            return;
        };
        if !changed(&self.told_hosts, &now) {
            return;
        }
        for plugin in self.listening(Topic::Hosts) {
            plugin.latest("hosts", now.clone());
        }
    }

    /// Follows the Rex servers, telling plugins when how they stand changes.
    pub(super) async fn follow_hosts(self: Arc<Self>) {
        let Some(services) = self.services() else {
            return;
        };
        let mut ticks = services.rex.ticks();
        drop(services);
        while ticks.changed().await.is_ok() {
            self.tell_hosts();
        }
    }

    fn anyone_listens(&self, topic: Topic) -> bool {
        self.inner()
            .loaded
            .values()
            .any(|loaded| loaded.running.is_some() && loaded.topics.contains(&topic))
    }

    /// The running plugins that listen on `topic` and may see the workspace.
    fn listening(&self, topic: Topic) -> Vec<Arc<Plugin>> {
        self.inner()
            .loaded
            .values()
            .filter(|loaded| loaded.topics.contains(&topic))
            .filter(|loaded| allows(&loaded.grants, Kind::WorkspaceRead, None))
            .filter_map(|loaded| {
                loaded
                    .running
                    .as_ref()
                    .map(|running| Arc::clone(&running.plugin))
            })
            .collect()
    }
}

/// Keeps `now` as what was told, and says whether it is otherwise than before. The
/// first time counts as a change only if a listener may have missed nothing: it is.
fn changed(told: &std::sync::Mutex<Option<Value>>, now: &Value) -> bool {
    let mut told = told.lock().unwrap_or_else(PoisonError::into_inner);
    if told.as_ref() == Some(now) {
        return false;
    }
    *told = Some(now.clone());
    true
}

/// The failure of a connection that would not be encrypted, which the user agrees to.
const UNENCRYPTED: &str = "confirmation_required";

/// The window the user works in, for what a plugin does in their place: none while no
/// window of Lume has the keyboard, which is refused with `refusal`.
fn working_window(services: &Services, refusal: &str) -> Result<WindowId, ApiError> {
    services
        .panes
        .focused_window()
        .filter(|window| services.shell.window_focused(*window))
        .ok_or_else(|| api_error(ErrorCode::Denied, refusal))
}

/// Why a server is not connected, as a sentence: none while it is, or is being, and
/// where nothing asked for it to be.
fn reason_of(state: &Value) -> Option<String> {
    let error = state["error"].as_str().unwrap_or_default().trim();
    let ended = |text: &str| {
        if text.is_empty() || text.ends_with(['.', '!', '?']) {
            text.to_owned()
        } else {
            format!("{text}.")
        }
    };
    match state["kind"].as_str()? {
        "waiting" => Some(
            format!(
                "The connection was lost and is being made again. {}",
                ended(error)
            )
            .trim_end()
            .to_owned(),
        ),
        "failed" if state["code"].as_str() == Some(UNENCRYPTED) => Some(
            "The connection would not be encrypted. Connect from the title bar to agree to that."
                .to_owned(),
        ),
        "failed" if error.is_empty() => Some("The server could not be reached.".to_owned()),
        "failed" => Some(ended(error)),
        _ => None,
    }
}

/// A Rex server as the pages are told of it, as a host.
fn server_entry(server: &Value) -> Option<HostEntry> {
    let id = server["id"].as_str()?;
    // An address that cannot be reached has no server to show.
    if id.contains('?') {
        return None;
    }
    let state = match server["state"]["kind"].as_str() {
        Some("connected") => HostState::Connected,
        Some("connecting") => HostState::Connecting,
        Some("waiting") => HostState::Waiting,
        Some("failed") => HostState::Failed,
        Some("absent") => return None,
        _ => HostState::Idle,
    };
    let on_show = server["on_show"].as_str();
    let sessions = server["sessions"]
        .as_array()
        .map(|sessions| {
            sessions
                .iter()
                .filter_map(|session| {
                    let id = session["id"].as_str()?;
                    Some(HostSession {
                        id: id.to_owned(),
                        name: session["label"].as_str().unwrap_or(id).to_owned(),
                        shown: on_show == Some(id),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(HostEntry {
        id: id.to_owned(),
        label: server["label"].as_str().unwrap_or(id).to_owned(),
        kind: HostKind::Rex,
        state,
        latency_ms: server["latency_ms"]
            .as_u64()
            .map(|ms| u32::try_from(ms).unwrap_or(u32::MAX)),
        reason: reason_of(&server["state"]),
        sessions: Some(sessions),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_listed_with_its_sessions_and_the_one_on_show() {
        let server = json!({
            "id": "rex:devbox:7300",
            "label": "devbox-01",
            "state": { "kind": "connected" },
            "sessions": [
                { "id": "s1", "label": "main" },
                { "id": "s2", "label": "infra" },
            ],
            "on_show": "s2",
            "latency_ms": 12,
        });
        let entry = server_entry(&server).unwrap();
        assert_eq!(entry.kind, HostKind::Rex);
        assert_eq!(entry.state, HostState::Connected);
        assert_eq!(entry.latency_ms, Some(12));
        let sessions = entry.sessions.unwrap();
        assert_eq!(sessions.len(), 2);
        assert!(!sessions[0].shown);
        assert!(sessions[1].shown);
        assert_eq!(sessions[1].name, "infra");
    }

    #[test]
    fn an_address_that_cannot_be_reached_and_an_absent_local_server_are_left_out() {
        let unusable = json!({ "id": "rex:?bad", "label": "bad", "state": { "kind": "failed" } });
        assert!(server_entry(&unusable).is_none());
        let absent = json!({ "id": "rex:local", "label": "local", "state": { "kind": "absent" } });
        assert!(server_entry(&absent).is_none());
    }

    #[test]
    fn a_server_that_is_not_connected_says_why() {
        let lost = json!({ "kind": "waiting", "error": "the server closed the connection" });
        assert_eq!(
            reason_of(&lost).as_deref(),
            Some(
                "The connection was lost and is being made again. the server closed the connection."
            )
        );
        let failed =
            json!({ "kind": "failed", "code": "unreachable", "error": "No route to host." });
        assert_eq!(reason_of(&failed).as_deref(), Some("No route to host."));
        let plain = json!({ "kind": "failed", "code": "confirmation_required", "error": "x" });
        assert!(
            reason_of(&plain)
                .unwrap()
                .starts_with("The connection would not be encrypted.")
        );
        assert_eq!(reason_of(&json!({ "kind": "connected" })), None);
        assert_eq!(reason_of(&json!({ "kind": "idle" })), None);
        let server = json!({ "id": "rex:devbox:7300", "label": "devbox-01", "state": failed });
        assert_eq!(
            server_entry(&server).unwrap().reason.as_deref(),
            Some("No route to host.")
        );
    }

    #[test]
    fn what_was_told_is_told_again_only_when_it_changed() {
        let told = std::sync::Mutex::new(None);
        assert!(changed(&told, &json!([1])));
        assert!(!changed(&told, &json!([1])));
        assert!(changed(&told, &json!([2])));
    }
}
