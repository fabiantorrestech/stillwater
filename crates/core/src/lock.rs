//! Locks.
//!
//! A lock guards loosening changes. It is either closed or open; while open,
//! loosening is allowed. How it opens depends on its kind:
//!
//! - `Code`: type back a random code the daemon shows; opens for a short window.
//! - `Cooldown`: ask to unlock, then wait; once the wait is over it stays open
//!   for `relock_secs`, then closes again (so you must actually use it).
//! - `Until`: closed until a fixed time, then open for good.
//! - `Friend`: enter the friend password; opens for a short window.
//! - `Restart`: opens once the computer has been restarted since it locked.
//! - `OutsideSchedule`: opens only while the item's schedule is not active.
//!
//! Any lock can also refuse to open while its item is in force
//! (`hold_while_active`).
//!
//! Secrets (the friend password hash, pending codes) live in the daemon; this
//! module only models time and state.

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::PolicyError;

/// How long a lock stays open after a successful code or password unlock.
pub const UNLOCK_WINDOW_SECS: i64 = 5 * 60;
/// Default for how long a finished cooldown stays open (DigitalZen's "spring lock").
pub const DEFAULT_RELOCK_SECS: u64 = 60 * 60;
/// Allowed lengths for random code locks.
pub const CODE_LEN_RANGE: std::ops::RangeInclusive<u16> = 8..=512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LockKind {
    Code {
        length: u16,
    },
    Cooldown {
        wait_secs: u64,
        #[serde(default = "default_relock")]
        relock_secs: u64,
    },
    Until {
        at: Timestamp,
    },
    Friend,
    Restart,
    OutsideSchedule,
    /// Your own password (at least 6 characters). Only its Argon2 hash is
    /// kept; `new_password` is how a client sets it; the daemon hashes it
    /// and drops it before storing.
    Password {
        #[serde(default)]
        phc: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_password: Option<String>,
    },
}

/// Shortest own password for a password lock.
pub const MIN_LOCK_PASSWORD_CHARS: usize = 6;

fn default_relock() -> u64 {
    DEFAULT_RELOCK_SECS
}

/// Mutable lock state, owned by the daemon. Clients cannot set it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_until: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_started: Option<Timestamp>,
    /// Restart locks: the boot this lock was closed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    /// Restart locks: the computer has restarted since.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restarted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lock {
    pub kind: LockKind,
    #[serde(default)]
    pub state: LockState,
    /// Never opens while its item is blocking or scheduled to block.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_while_active: bool,
}

/// What a closed lock needs before it opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LockNeeds {
    Open {
        until: Option<Timestamp>,
    },
    Code {
        length: u16,
    },
    Friend,
    StartCooldown {
        wait_secs: u64,
    },
    Wait {
        until: Timestamp,
    },
    /// Restart the computer, then it opens.
    Restart,
    /// Opens when the item's schedule is not active.
    OutsideSchedule,
    /// Your own lock password.
    Password,
}

fn secs(n: u64) -> SignedDuration {
    SignedDuration::from_secs(i64::try_from(n).unwrap_or(i64::MAX))
}

impl Lock {
    pub fn new(kind: LockKind) -> Result<Self, PolicyError> {
        match &kind {
            LockKind::Code { length } if !CODE_LEN_RANGE.contains(length) => {
                return Err(PolicyError::Lock(format!(
                    "code length must be between {} and {}",
                    CODE_LEN_RANGE.start(),
                    CODE_LEN_RANGE.end()
                )));
            }
            LockKind::Cooldown { wait_secs, .. }
                if *wait_secs == 0 || *wait_secs > 30 * 24 * 3600 =>
            {
                return Err(PolicyError::Lock(
                    "cooldown must be between 1 second and 30 days".into(),
                ));
            }
            _ => {}
        }
        Ok(Self {
            kind,
            state: LockState::default(),
            hold_while_active: false,
        })
    }

    pub fn is_open(&self, now: Timestamp) -> bool {
        matches!(self.needs(now), LockNeeds::Open { .. })
    }

    pub fn needs(&self, now: Timestamp) -> LockNeeds {
        if let Some(t) = self.state.open_until
            && now < t
        {
            return LockNeeds::Open { until: Some(t) };
        }
        match &self.kind {
            LockKind::Until { at } => {
                if now >= *at {
                    LockNeeds::Open { until: None }
                } else {
                    LockNeeds::Wait { until: *at }
                }
            }
            LockKind::Cooldown {
                wait_secs,
                relock_secs,
            } => match self.state.cooldown_started {
                Some(s) => {
                    let ready = s.saturating_add(secs(*wait_secs)).unwrap_or(Timestamp::MAX);
                    let closes = ready
                        .saturating_add(secs(*relock_secs))
                        .unwrap_or(Timestamp::MAX);
                    if now < ready {
                        LockNeeds::Wait { until: ready }
                    } else if now < closes {
                        LockNeeds::Open {
                            until: Some(closes),
                        }
                    } else {
                        LockNeeds::StartCooldown {
                            wait_secs: *wait_secs,
                        }
                    }
                }
                None => LockNeeds::StartCooldown {
                    wait_secs: *wait_secs,
                },
            },
            LockKind::Code { length } => LockNeeds::Code { length: *length },
            LockKind::Friend => LockNeeds::Friend,
            LockKind::Password { .. } => LockNeeds::Password,
            LockKind::Restart => {
                if self.state.restarted {
                    LockNeeds::Open { until: None }
                } else {
                    LockNeeds::Restart
                }
            }
            // The item decides (see `BlockItem::lock_needs`); on its own it
            // stays closed.
            LockKind::OutsideSchedule => LockNeeds::OutsideSchedule,
        }
    }

    /// Restart locks: remember the boot they closed in, and open once the
    /// boot changes.
    pub fn note_boot(&mut self, boot: &str) -> bool {
        if self.kind != LockKind::Restart || self.state.restarted {
            return false;
        }
        match &self.state.boot_id {
            None => {
                self.state.boot_id = Some(boot.to_owned());
                true
            }
            Some(b) if b != boot => {
                self.state.restarted = true;
                true
            }
            Some(_) => false,
        }
    }

    /// Record a successful code or password unlock.
    pub fn open_for_window(&mut self, now: Timestamp) {
        self.state.open_until = now
            .checked_add(SignedDuration::from_secs(UNLOCK_WINDOW_SECS))
            .ok();
    }

    /// Start a cooldown, unless one is already running or finished-and-open.
    pub fn start_cooldown(&mut self, now: Timestamp) -> Result<(), PolicyError> {
        match self.needs(now) {
            LockNeeds::StartCooldown { .. } => {
                self.state.cooldown_started = Some(now);
                Ok(())
            }
            LockNeeds::Wait { .. } | LockNeeds::Open { .. } => Ok(()),
            _ => Err(PolicyError::Lock("this lock has no cooldown".into())),
        }
    }

    /// Close the lock again immediately (e.g. after the change was made).
    pub fn relock(&mut self) {
        self.state = LockState::default();
    }

    /// True if replacing `self` by `new` makes the lock at least as strong.
    pub fn is_at_least_as_strong(new: &LockKind, old: &LockKind) -> bool {
        match (new, old) {
            (a, b) if a == b => true,
            (LockKind::Until { at: n }, LockKind::Until { at: o }) => n >= o,
            (
                LockKind::Cooldown {
                    wait_secs: nw,
                    relock_secs: nr,
                },
                LockKind::Cooldown {
                    wait_secs: ow,
                    relock_secs: or,
                },
            ) => nw >= ow && nr <= or,
            (LockKind::Code { length: n }, LockKind::Code { length: o }) => n >= o,
            (LockKind::Password { phc: n, .. }, LockKind::Password { phc: o, .. }) => n == o,
            _ => false,
        }
    }

    /// Replacing `old` by `new` keeps it at least as strong, flags included.
    pub fn stronger_or_equal(new: &Self, old: &Self) -> bool {
        Self::is_at_least_as_strong(&new.kind, &old.kind)
            && (new.hold_while_active || !old.hold_while_active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    #[test]
    fn until_lock() {
        let l = Lock::new(LockKind::Until { at: t(100) }).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!l.is_open(t(99)));
        assert!(l.is_open(t(100)));
    }

    #[test]
    fn cooldown_opens_then_relocks() {
        let mut l = Lock::new(LockKind::Cooldown {
            wait_secs: 60,
            relock_secs: 30,
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(l.needs(t(0)), LockNeeds::StartCooldown { wait_secs: 60 });
        assert!(l.start_cooldown(t(0)).is_ok());
        assert_eq!(l.needs(t(10)), LockNeeds::Wait { until: t(60) });
        assert!(l.is_open(t(60)));
        assert!(l.is_open(t(89)));
        assert!(!l.is_open(t(90)));
        // Starting again does not reset a running wait.
        let mut l2 = l.clone();
        assert!(l2.start_cooldown(t(30)).is_ok());
        assert_eq!(l2.state.cooldown_started, Some(t(0)));
    }

    #[test]
    fn code_window() {
        let mut l =
            Lock::new(LockKind::Code { length: 32 }).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!l.is_open(t(0)));
        l.open_for_window(t(0));
        assert!(l.is_open(t(UNLOCK_WINDOW_SECS - 1)));
        assert!(!l.is_open(t(UNLOCK_WINDOW_SECS)));
        assert!(Lock::new(LockKind::Code { length: 2 }).is_err());
    }

    #[test]
    fn restart_lock() {
        let mut l = Lock::new(LockKind::Restart).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(l.needs(t(0)), LockNeeds::Restart);
        assert!(l.note_boot("a"));
        assert!(!l.note_boot("a"));
        assert!(!l.is_open(t(0)));
        assert!(l.note_boot("b"));
        assert!(l.is_open(t(0)));
        l.relock();
        assert!(l.note_boot("b"));
        assert!(!l.is_open(t(0)));
    }

    #[test]
    fn strength() {
        assert!(Lock::is_at_least_as_strong(
            &LockKind::Until { at: t(10) },
            &LockKind::Until { at: t(5) }
        ));
        assert!(!Lock::is_at_least_as_strong(
            &LockKind::Until { at: t(1) },
            &LockKind::Until { at: t(5) }
        ));
        assert!(!Lock::is_at_least_as_strong(
            &LockKind::Code { length: 8 },
            &LockKind::Friend
        ));
    }
}
