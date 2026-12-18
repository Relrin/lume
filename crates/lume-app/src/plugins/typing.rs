//! Standing leave for a plugin to type into terminals without asking each time.
//!
//! A plugin that holds `panes.write` with `prompt = "each"` has every use approved by
//! the user, who is shown the text. That is right for a plugin that types now and then,
//! and wrong for one that carries work from one terminal to the next while the user is
//! away: so the plugin may ask once, naming the panes, why and for how long, and what it
//! is given lets it type into those panes until then.
//!
//! What is given is narrow. It is the plugin's own and nobody else's, it names panes and
//! the sessions they showed when the user agreed, and a pane that has since come to show
//! another session is no longer covered. It ends when its time is up, when the plugin
//! takes it back, and when the plugin is changed, turned off or removed. It is kept in
//! memory only, so it does not outlast the application. It outlasts the plugin's code
//! being stopped for doing nothing: the user agreed to the plugin, for a time.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use lume_layout::PaneId;
use lume_plugin::broker::grant_of;
use lume_plugin::permissions::{Kind, Prompt};
use lume_plugin_api::types::{PanesGrant, PanesRevoke};
use lume_plugin_api::{ApiError, ErrorCode};
use serde_json::json;

use super::asking::{REASON_MAX, plain, too_long};
use super::{Plugins, api_error};
use crate::carrier::SessionKey;
use crate::tuning::{
    TYPING_LEAVE_DEFAULT, TYPING_LEAVE_MAX, TYPING_LEAVE_PANES_MAX, TYPING_LEAVES_MAX,
};

/// One leave the user gave: whose it is, the panes with the sessions they showed, and
/// when it ends.
struct Leave {
    local: String,
    panes: Vec<(PaneId, SessionKey)>,
    until: Instant,
}

/// The leaves in force, by the name each was given.
#[derive(Default)]
pub(super) struct Standing {
    leaves: Mutex<HashMap<String, Leave>>,
    next: AtomicU64,
}

impl Standing {
    fn leaves(&self) -> std::sync::MutexGuard<'_, HashMap<String, Leave>> {
        self.leaves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Keeps a leave for `local` over `panes` until `until`, and gives its name. Those
    /// whose time is up are dropped first; `None` when the plugin holds as many as it may.
    fn give(
        &self,
        local: &str,
        panes: Vec<(PaneId, SessionKey)>,
        until: Instant,
        now: Instant,
    ) -> Option<String> {
        let mut leaves = self.leaves();
        leaves.retain(|_, leave| leave.until > now);
        let held = leaves.values().filter(|leave| leave.local == local).count();
        if held >= TYPING_LEAVES_MAX {
            return None;
        }
        let name = format!("typing-{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        leaves.insert(
            name.clone(),
            Leave {
                local: local.to_owned(),
                panes,
                until,
            },
        );
        Some(name)
    }

    /// Whether the leave `name` lets `local` type into `pane` while it shows `session`.
    fn covers(
        &self,
        local: &str,
        name: &str,
        pane: PaneId,
        session: &SessionKey,
        now: Instant,
    ) -> bool {
        let mut leaves = self.leaves();
        let Some(leave) = leaves.get(name) else {
            return false;
        };
        if leave.until <= now {
            leaves.remove(name);
            return false;
        }
        leave.local == local
            && leave
                .panes
                .iter()
                .any(|(covered, shown)| *covered == pane && shown == session)
    }

    /// Ends one of `local`'s leaves. Another plugin's is left alone.
    fn end(&self, local: &str, name: &str) {
        let mut leaves = self.leaves();
        if leaves.get(name).is_some_and(|leave| leave.local == local) {
            leaves.remove(name);
        }
    }

    /// Ends every leave `local` holds: it was changed, turned off or removed.
    pub(super) fn end_all(&self, local: &str) {
        self.leaves().retain(|_, leave| leave.local != local);
    }
}

/// How long a leave lasts for the minutes a plugin asked: its own default when it named
/// none, and never longer than the longest.
fn lasting(minutes: Option<u32>) -> Duration {
    match minutes {
        None => TYPING_LEAVE_DEFAULT,
        Some(minutes) => Duration::from_secs(u64::from(minutes.max(1)) * 60).min(TYPING_LEAVE_MAX),
    }
}

/// A length of time as the user is told it.
fn spoken(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (0, 1) => "minute".to_owned(),
        (0, minutes) => format!("{minutes} minutes"),
        (1, 0) => "hour".to_owned(),
        (hours, 0) => format!("{hours} hours"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

impl Plugins {
    /// Asks the user to let the plugin type into the panes it names without asking each
    /// time, and gives the leave's name if they agree. A plugin whose uses are not
    /// approved one by one is given it without a question: nothing would be asked anyway.
    pub(super) async fn grant_typing(
        &self,
        local: &str,
        asked: PanesGrant,
    ) -> Result<Option<String>, ApiError> {
        if asked.panes.is_empty() {
            return Err(api_error(ErrorCode::Invalid, "no pane is named"));
        }
        if asked.panes.len() > TYPING_LEAVE_PANES_MAX {
            return Err(api_error(
                ErrorCode::TooLarge,
                format!("one leave covers {TYPING_LEAVE_PANES_MAX} panes at most"),
            ));
        }
        let reason = asked.options.reason.unwrap_or_default();
        if reason.chars().count() > REASON_MAX {
            return Err(too_long("the reason", REASON_MAX));
        }
        let mut panes: Vec<(PaneId, SessionKey)> = Vec::new();
        let mut shown: Vec<String> = Vec::new();
        for pane in &asked.panes {
            let (id, key) = self.pane_session(pane)?;
            if panes.iter().any(|(covered, _)| *covered == id) {
                continue;
            }
            shown.push(self.pane_place(id, pane));
            panes.push((id, key));
        }
        let time = lasting(asked.options.minutes);
        let each = {
            let inner = self.inner();
            inner
                .loaded
                .get(local)
                .and_then(|loaded| grant_of(&loaded.grants, Kind::PanesWrite))
                .is_some_and(|grant| grant.prompt == Prompt::Each)
        };
        if each {
            let answer = self
                .ask_user(
                    local,
                    json!({
                        "kind": "permission",
                        "permission": Kind::PanesWrite.as_str(),
                        "what": format!(
                            "Type into these terminals without asking you each time, for the \
                             next {}: {}",
                            spoken(time),
                            shown.join("; ")
                        ),
                        "warning": "You are not shown the text first. A shell or an agent \
                                    running there acts on it as if you had typed it.",
                        "reason": plain(&reason, REASON_MAX),
                    }),
                )
                .await?;
            let allowed = answer["allow"] == true;
            let scope = format!("without asking, {}", shown.join("; "));
            self.broker
                .record(local, Kind::PanesWrite, Some(&scope), allowed);
            if !allowed {
                return Ok(None);
            }
        }
        let now = Instant::now();
        self.typing
            .give(local, panes, now + time, now)
            .map(Some)
            .ok_or_else(|| {
                api_error(
                    ErrorCode::TooLarge,
                    format!("a plugin holds {TYPING_LEAVES_MAX} such leaves at most at once"),
                )
            })
    }

    /// Takes back a leave the plugin was given.
    pub(super) fn revoke_typing(&self, local: &str, asked: &PanesRevoke) {
        self.typing.end(local, &asked.grant);
    }

    /// Whether the leave a plugin names lets it type into a pane as it stands now.
    pub(super) fn may_type(
        &self,
        local: &str,
        leave: &str,
        pane: PaneId,
        session: &SessionKey,
    ) -> bool {
        self.typing
            .covers(local, leave, pane, session, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lume_proto::{BackendId, SessionId};

    fn pane(n: u32) -> PaneId {
        PaneId::new(n)
    }

    fn session(n: u64) -> SessionKey {
        SessionKey {
            backend: BackendId("local".to_owned()),
            session: SessionId::new(n).expect("not zero"),
        }
    }

    fn given(standing: &Standing, local: &str, now: Instant) -> String {
        standing
            .give(
                local,
                vec![(pane(1), session(1)), (pane(2), session(2))],
                now + Duration::from_secs(600),
                now,
            )
            .expect("a leave")
    }

    #[test]
    fn a_leave_covers_the_panes_it_names_and_no_other() {
        let standing = Standing::default();
        let now = Instant::now();
        let leave = given(&standing, "a", now);
        assert!(standing.covers("a", &leave, pane(1), &session(1), now));
        assert!(standing.covers("a", &leave, pane(2), &session(2), now));
        assert!(!standing.covers("a", &leave, pane(3), &session(3), now));
    }

    #[test]
    fn a_pane_that_came_to_show_another_session_is_not_covered() {
        let standing = Standing::default();
        let now = Instant::now();
        let leave = given(&standing, "a", now);
        assert!(!standing.covers("a", &leave, pane(1), &session(9), now));
    }

    #[test]
    fn a_leave_is_its_plugins_own() {
        let standing = Standing::default();
        let now = Instant::now();
        let leave = given(&standing, "a", now);
        assert!(!standing.covers("b", &leave, pane(1), &session(1), now));
        standing.end("b", &leave);
        assert!(standing.covers("a", &leave, pane(1), &session(1), now));
    }

    #[test]
    fn a_leave_ends_when_its_time_is_up() {
        let standing = Standing::default();
        let now = Instant::now();
        let leave = given(&standing, "a", now);
        let later = now + Duration::from_secs(601);
        assert!(!standing.covers("a", &leave, pane(1), &session(1), later));
        // And it is gone, not merely refused.
        assert!(!standing.covers("a", &leave, pane(1), &session(1), now));
    }

    #[test]
    fn a_leave_taken_back_covers_nothing() {
        let standing = Standing::default();
        let now = Instant::now();
        let leave = given(&standing, "a", now);
        standing.end("a", &leave);
        assert!(!standing.covers("a", &leave, pane(1), &session(1), now));
    }

    #[test]
    fn a_plugin_that_is_changed_loses_every_leave_it_held() {
        let standing = Standing::default();
        let now = Instant::now();
        let first = given(&standing, "a", now);
        let second = given(&standing, "a", now);
        let other = given(&standing, "b", now);
        standing.end_all("a");
        assert!(!standing.covers("a", &first, pane(1), &session(1), now));
        assert!(!standing.covers("a", &second, pane(1), &session(1), now));
        assert!(standing.covers("b", &other, pane(1), &session(1), now));
    }

    #[test]
    fn a_plugin_holds_only_so_many_leaves_and_spent_ones_make_room() {
        let standing = Standing::default();
        let now = Instant::now();
        for _ in 0..TYPING_LEAVES_MAX {
            given(&standing, "a", now);
        }
        assert!(
            standing
                .give(
                    "a",
                    vec![(pane(1), session(1))],
                    now + Duration::from_secs(1),
                    now
                )
                .is_none()
        );
        // Another plugin's count is its own.
        given(&standing, "b", now);
        let later = now + Duration::from_secs(601);
        assert!(
            standing
                .give(
                    "a",
                    vec![(pane(1), session(1))],
                    later + Duration::from_secs(1),
                    later
                )
                .is_some()
        );
    }

    #[test]
    fn a_leave_lasts_what_was_asked_within_the_longest() {
        assert_eq!(lasting(None), TYPING_LEAVE_DEFAULT);
        assert_eq!(lasting(Some(0)), Duration::from_secs(60));
        assert_eq!(lasting(Some(30)), Duration::from_secs(30 * 60));
        assert_eq!(lasting(Some(u32::MAX)), TYPING_LEAVE_MAX);
    }

    #[test]
    fn a_time_is_told_in_hours_and_minutes() {
        assert_eq!(spoken(Duration::from_secs(60)), "minute");
        assert_eq!(spoken(Duration::from_secs(45 * 60)), "45 minutes");
        assert_eq!(spoken(Duration::from_secs(3600)), "hour");
        assert_eq!(spoken(Duration::from_secs(2 * 3600)), "2 hours");
        assert_eq!(spoken(Duration::from_secs(90 * 60)), "1 h 30 min");
    }
}
