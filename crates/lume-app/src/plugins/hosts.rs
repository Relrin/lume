//! The machines sessions can be on, as plugins see them, and the workspaces there are:
//! what `hosts.list` and `workspace.list` give, and the events that say they changed.
//!
//! This machine comes first, then the Rex servers the user added, then the machines
//! sessions reached over SSH or into WSL. A plugin with `hosts.show` may put a server's
//! session on show, as choosing it in the title bar does, while a window of Lume has
//! the keyboard.

use std::sync::{Arc, PoisonError};

use lume_plugin::permissions::Kind;
use lume_plugin_api::types::{
    FocusedPane, HostEntry, HostKind, HostSession, HostState, HostsShow, MachineKind, Topic,
};
use lume_plugin_api::{ApiError, ErrorCode};
use lume_plugin_runtime::Plugin;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use super::calls::{from_command, workspaces_of_panes};
use super::{Plugins, allows, api_error};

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
            sessions: None,
        }];
        let Some(services) = self.services() else {
            return hosts;
        };
        let servers = services.rex.view();
        if let Some(listed) = servers["hosts"].as_array() {
            hosts.extend(listed.iter().filter_map(server_entry));
        }
        let mut elsewhere: Vec<HostEntry> = self
            .state
            .machines()
            .into_values()
            .filter_map(|machine| {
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
                    state: HostState::Connected,
                    latency_ms: None,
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
        let window = services
            .panes
            .focused_window()
            .filter(|window| services.shell.window_focused(*window))
            .ok_or_else(|| {
                api_error(
                    ErrorCode::Denied,
                    "a session is put on show only while a window of Lume has the keyboard",
                )
            })?;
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
    fn what_was_told_is_told_again_only_when_it_changed() {
        let told = std::sync::Mutex::new(None);
        assert!(changed(&told, &json!([1])));
        assert!(!changed(&told, &json!([1])));
        assert!(changed(&told, &json!([2])));
    }
}
