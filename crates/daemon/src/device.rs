//! Device blocks ("Frozen Turkey"): keep the screen locked, keep the user
//! logged out, or keep the computer off for a set time.
//!
//! Safety: at most 24 h from the start whatever the end says, the first one
//! is a 5-minute trial, text consoles are never touched (so the friend
//! password can end it from Ctrl+Alt+F3), and a shutdown waits a minute
//! (two after a boot) with a notice first.

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
pub use stillwater_proto::DeviceAction;

pub const MAX_MINUTES: u32 = 24 * 60;
pub const TRIAL_MINUTES: u32 = 5;
pub const SHUTDOWN_NOTICE_SECS: i64 = 60;
pub const SHUTDOWN_BOOT_GRACE_SECS: i64 = 120;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceBlock {
    pub action: DeviceAction,
    pub started: Timestamp,
    pub until: Timestamp,
}

impl DeviceBlock {
    /// In force now (the 24-hour cap is checked on its own).
    pub fn active(&self, now: Timestamp) -> bool {
        let cap = self
            .started
            .checked_add(SignedDuration::from_mins(i64::from(MAX_MINUTES)))
            .unwrap_or(self.started);
        now >= self.started && now < self.until && now < cap
    }
}

pub fn effective_minutes(requested: u32, trial_done: bool) -> u32 {
    if trial_done {
        requested.clamp(1, MAX_MINUTES)
    } else {
        TRIAL_MINUTES
    }
}

/// One login session as `loginctl list-sessions -o json` and `show-session`
/// describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub uid: u32,
    pub kind: String,
}

impl Session {
    pub fn graphical(&self) -> bool {
        matches!(self.kind.as_str(), "x11" | "wayland" | "mir")
    }
}

/// Parse `loginctl list-sessions -o json`.
pub fn parse_sessions(json: &str) -> Vec<(String, u32)> {
    serde_json::from_str::<Vec<serde_json::Value>>(json)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            Some((
                v.get("session")?.as_str()?.to_owned(),
                u32::try_from(v.get("uid")?.as_u64()?).ok()?,
            ))
        })
        .collect()
}

/// What to do now: `loginctl` arguments for each of the owner's graphical
/// sessions.
pub fn session_commands(
    action: DeviceAction,
    owner: u32,
    sessions: &[Session],
) -> Vec<Vec<String>> {
    let verb = match action {
        DeviceAction::LockScreen => "lock-session",
        DeviceAction::LogOut => "terminate-session",
        DeviceAction::Shutdown => return Vec::new(),
    };
    sessions
        .iter()
        .filter(|s| s.uid == owner && s.graphical())
        .map(|s| vec![verb.to_owned(), s.id.clone()])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Timestamp {
        s.parse().unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn cap_and_trial() {
        let b = DeviceBlock {
            action: DeviceAction::LockScreen,
            started: t("2026-12-07T10:00:00Z"),
            until: t("2026-12-09T10:00:00Z"),
        };
        assert!(b.active(t("2026-12-07T12:00:00Z")));
        assert!(!b.active(t("2026-12-08T10:00:01Z")), "never past 24 h");
        assert!(!b.active(t("2026-12-07T09:00:00Z")), "clock set back");
        assert_eq!(effective_minutes(600, false), TRIAL_MINUTES);
        assert_eq!(effective_minutes(5000, true), MAX_MINUTES);
    }

    #[test]
    fn sessions() {
        let list = parse_sessions(
            r#"[{"session":"c2","uid":1000,"user":"me","seat":"seat0","tty":"tty7","state":"active"},{"session":"5","uid":1000,"user":"me","tty":"tty3"},{"session":"7","uid":1001}]"#,
        );
        assert_eq!(list.len(), 3);
        let s = vec![
            Session {
                id: "c2".into(),
                uid: 1000,
                kind: "x11".into(),
            },
            Session {
                id: "5".into(),
                uid: 1000,
                kind: "tty".into(),
            },
            Session {
                id: "7".into(),
                uid: 1001,
                kind: "x11".into(),
            },
        ];
        assert_eq!(
            session_commands(DeviceAction::LogOut, 1000, &s),
            vec![vec!["terminate-session".to_owned(), "c2".to_owned()]]
        );
        assert_eq!(
            session_commands(DeviceAction::Shutdown, 1000, &s),
            Vec::<Vec<String>>::new()
        );
    }
}
