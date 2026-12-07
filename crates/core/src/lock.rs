//! Locks.
//!
//! A lock guards loosening changes. It is either closed or open; while open,
//! loosening is allowed. A lock has one or several kinds; how each opens:
//!
//! - `Code`: type back a random code the daemon shows; opens for a short window.
//! - `Cooldown`: ask to unlock, then wait; once the wait is over it stays open
//!   for `relock_secs`, then closes again (so you must actually use it).
//! - `Until`: closed until a fixed time, then open for good.
//! - `Friend`: enter the friend password; opens for a short window.
//! - `Restart`: opens once the computer has been restarted since it locked.
//! - `OutsideSchedule`: opens only while the item's schedule is not active.
//! - `Password`: your own lock password; opens for a short window.
//!
//! A lock with several kinds (a *combined* lock) opens only when every kind
//! is satisfied at the same moment. Each kind is a *step*:
//!
//! - proof steps (code, friend, password) are recorded when the proof is
//!   given and keep counting for [`STEP_WINDOW_SECS`] (or until relocked);
//! - time steps (until, restart, outside_schedule, a finished cooldown) are
//!   checked at the moment of opening.
//!
//! When the last step is satisfied the daemon opens the lock
//! ([`Lock::try_open`]) for [`UNLOCK_WINDOW_SECS`], cut short when a
//! cooldown's open period ends first. A combined lock without proof steps
//! is simply open while all its time steps hold. A lock with one kind
//! behaves exactly as it always has.
//!
//! Any lock can also refuse to open while its item is in force
//! (`hold_while_active`).
//!
//! Secrets (the friend password hash, pending codes) live in the daemon; this
//! module only models time and state.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::PolicyError;

/// How long a lock stays open after a successful code or password unlock.
pub const UNLOCK_WINDOW_SECS: i64 = 5 * 60;
/// Combined locks: how long a given proof (code, friend password, own
/// password) keeps counting while the other steps are completed.
pub const STEP_WINDOW_SECS: i64 = 10 * 60;
/// Default for how long a finished cooldown stays open (DigitalZen's "spring lock").
pub const DEFAULT_RELOCK_SECS: u64 = 60 * 60;
/// Allowed lengths for random code locks.
pub const CODE_LEN_RANGE: std::ops::RangeInclusive<u16> = 8..=512;
/// A lock has at most one kind of each type, so at most this many.
pub const MAX_LOCK_KINDS: usize = 7;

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

/// The type of a lock kind, without its parameters: one step of unlocking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Code,
    Cooldown,
    Until,
    Friend,
    Restart,
    OutsideSchedule,
    Password,
}

impl LockKind {
    pub fn step(&self) -> StepKind {
        match self {
            Self::Code { .. } => StepKind::Code,
            Self::Cooldown { .. } => StepKind::Cooldown,
            Self::Until { .. } => StepKind::Until,
            Self::Friend => StepKind::Friend,
            Self::Restart => StepKind::Restart,
            Self::OutsideSchedule => StepKind::OutsideSchedule,
            Self::Password { .. } => StepKind::Password,
        }
    }
}

impl StepKind {
    /// Satisfied by something typed in (code, friend password, own password).
    pub fn takes_proof(self) -> bool {
        matches!(self, Self::Code | Self::Friend | Self::Password)
    }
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
    /// Combined locks: proof steps already given, and when.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub satisfied: BTreeMap<StepKind, Timestamp>,
}

/// A lock: one or several kinds (at most one of each type), all of which
/// must be satisfied for it to open.
///
/// JSON: `{"kinds":[…],"kind":<the first>,"state":{…},"hold_while_active":…}`.
/// `kind` is written for older readers; reading accepts `kinds`, or `kind`
/// alone (older clients and saved state), or both when `kind` is the first
/// of `kinds`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "LockRepr", into = "LockRepr")]
pub struct Lock {
    pub kinds: Vec<LockKind>,
    pub state: LockState,
    /// Never opens while its item is blocking or scheduled to block.
    pub hold_while_active: bool,
}

/// The wire and disk shape of a [`Lock`].
#[derive(Serialize, Deserialize)]
struct LockRepr {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kinds: Option<Vec<LockKind>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<LockKind>,
    #[serde(default)]
    state: LockState,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hold_while_active: bool,
}

impl From<Lock> for LockRepr {
    fn from(l: Lock) -> Self {
        Self {
            kind: l.kinds.first().cloned(),
            kinds: Some(l.kinds),
            state: l.state,
            hold_while_active: l.hold_while_active,
        }
    }
}

impl TryFrom<LockRepr> for Lock {
    type Error = String;
    fn try_from(r: LockRepr) -> Result<Self, String> {
        let kinds = match (r.kinds, r.kind) {
            (Some(ks), Some(k)) => {
                if ks.first() != Some(&k) {
                    return Err("lock: `kind` and `kinds` disagree; send only `kinds`".to_owned());
                }
                ks
            }
            (Some(ks), None) => ks,
            (None, Some(k)) => vec![k],
            (None, None) => return Err("lock: missing field `kinds`".to_owned()),
        };
        check_kinds(&kinds).map_err(|e| e.to_string())?;
        Ok(Self {
            kinds,
            state: r.state,
            hold_while_active: r.hold_while_active,
        })
    }
}

/// 1 to [`MAX_LOCK_KINDS`] kinds, no type twice.
fn check_kinds(kinds: &[LockKind]) -> Result<(), PolicyError> {
    if kinds.is_empty() {
        return Err(PolicyError::Lock("a lock needs at least one kind".into()));
    }
    if kinds.len() > MAX_LOCK_KINDS {
        return Err(PolicyError::Lock(format!(
            "a lock has at most {MAX_LOCK_KINDS} kinds"
        )));
    }
    for (i, k) in kinds.iter().enumerate() {
        if kinds[..i].iter().any(|o| o.step() == k.step()) {
            return Err(PolicyError::Lock(
                "each kind of lock can be used only once in a lock".into(),
            ));
        }
    }
    Ok(())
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
    /// A combined lock with steps still to do (see [`Lock::steps`]).
    Steps,
}

/// What a step still needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepNeeds {
    /// A code, the friend password or the lock password.
    Proof,
    /// A cooldown that has not been started (or ran out): ask to unlock.
    Start,
    /// A running cooldown or a lock-until: wait until `until`.
    Wait,
    /// Restart the computer.
    Restart,
    /// The rule is in force; wait until its schedule is over.
    OutsideSchedule,
}

/// One step of opening a lock, and where it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStep {
    #[serde(rename = "type")]
    pub kind: StepKind,
    /// Satisfied right now.
    pub done: bool,
    /// What is missing; absent when done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<StepNeeds>,
    /// A wait: when it ends. A given proof: until when it still counts. A
    /// finished cooldown: when its open period ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
    /// Code steps: how many characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<u16>,
    /// Cooldown steps: how long the wait is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_secs: Option<u64>,
}

impl LockStep {
    fn new(kind: StepKind) -> Self {
        Self {
            kind,
            done: false,
            needs: None,
            until: None,
            length: None,
            wait_secs: None,
        }
    }
    fn done(mut self, until: Option<Timestamp>) -> Self {
        self.done = true;
        self.until = until;
        self
    }
    fn needs(mut self, needs: StepNeeds, until: Option<Timestamp>) -> Self {
        self.needs = Some(needs);
        self.until = until;
        self
    }
}

/// Where a cooldown stands.
enum Cooldown {
    /// Not started, or its open period is over: ask again.
    Start,
    Waiting(Timestamp),
    /// Finished; open until then.
    Open(Timestamp),
}

fn secs(n: u64) -> SignedDuration {
    SignedDuration::from_secs(i64::try_from(n).unwrap_or(i64::MAX))
}

fn plus(t: Timestamp, s: i64) -> Timestamp {
    t.saturating_add(SignedDuration::from_secs(s))
        .unwrap_or(Timestamp::MAX)
}

impl Lock {
    /// A lock of one kind.
    pub fn new(kind: LockKind) -> Result<Self, PolicyError> {
        Self::with_kinds(vec![kind])
    }

    /// A lock of one or several kinds, all needed to open it.
    pub fn with_kinds(kinds: Vec<LockKind>) -> Result<Self, PolicyError> {
        check_kinds(&kinds)?;
        for kind in &kinds {
            match kind {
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
        }
        Ok(Self {
            kinds,
            state: LockState::default(),
            hold_while_active: false,
        })
    }

    /// Two or more kinds.
    pub fn is_combined(&self) -> bool {
        self.kinds.len() > 1
    }

    pub fn has(&self, step: StepKind) -> bool {
        self.kind(step).is_some()
    }

    pub fn kind(&self, step: StepKind) -> Option<&LockKind> {
        self.kinds.iter().find(|k| k.step() == step)
    }

    pub fn kind_mut(&mut self, step: StepKind) -> Option<&mut LockKind> {
        self.kinds.iter_mut().find(|k| k.step() == step)
    }

    /// The lock-until time, if it has one.
    pub fn until_at(&self) -> Option<Timestamp> {
        match self.kind(StepKind::Until) {
            Some(LockKind::Until { at }) => Some(*at),
            _ => None,
        }
    }

    fn takes_proofs(&self) -> bool {
        self.kinds.iter().any(|k| k.step().takes_proof())
    }

    fn cooldown(&self, now: Timestamp) -> Option<(Cooldown, u64)> {
        let Some(LockKind::Cooldown {
            wait_secs,
            relock_secs,
        }) = self.kind(StepKind::Cooldown)
        else {
            return None;
        };
        let state = match self.state.cooldown_started {
            Some(s) => {
                let ready = s.saturating_add(secs(*wait_secs)).unwrap_or(Timestamp::MAX);
                let closes = ready
                    .saturating_add(secs(*relock_secs))
                    .unwrap_or(Timestamp::MAX);
                if now < ready {
                    Cooldown::Waiting(ready)
                } else if now < closes {
                    Cooldown::Open(closes)
                } else {
                    Cooldown::Start
                }
            }
            None => Cooldown::Start,
        };
        Some((state, *wait_secs))
    }

    pub fn is_open(&self, now: Timestamp) -> bool {
        matches!(self.needs(now), LockNeeds::Open { .. })
    }

    /// What the lock needs, on its own: an outside-schedule kind counts as
    /// "in force" (closed). Items use [`Self::needs_at`] with their schedule.
    pub fn needs(&self, now: Timestamp) -> LockNeeds {
        self.needs_at(now, true)
    }

    /// What the lock needs, given whether its item is in force now.
    pub fn needs_at(&self, now: Timestamp, in_force: bool) -> LockNeeds {
        if let Some(t) = self.state.open_until
            && now < t
        {
            return LockNeeds::Open { until: Some(t) };
        }
        if self.is_combined() {
            let all_done = self.steps(now, in_force).iter().all(|s| s.done);
            if all_done && !self.takes_proofs() {
                // Only time steps: open while they all hold.
                let until = match self.cooldown(now) {
                    Some((Cooldown::Open(closes), _)) => Some(closes),
                    _ => None,
                };
                return LockNeeds::Open { until };
            }
            return LockNeeds::Steps;
        }
        let Some(kind) = self.kinds.first() else {
            return LockNeeds::Steps;
        };
        match kind {
            LockKind::Until { at } => {
                if now >= *at {
                    LockNeeds::Open { until: None }
                } else {
                    LockNeeds::Wait { until: *at }
                }
            }
            LockKind::Cooldown { .. } => match self.cooldown(now) {
                Some((Cooldown::Waiting(ready), _)) => LockNeeds::Wait { until: ready },
                Some((Cooldown::Open(closes), _)) => LockNeeds::Open {
                    until: Some(closes),
                },
                Some((Cooldown::Start, wait_secs)) => LockNeeds::StartCooldown { wait_secs },
                None => LockNeeds::Steps,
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
            // The item decides (see `BlockItem::lock_needs`).
            LockKind::OutsideSchedule => {
                if in_force {
                    LockNeeds::OutsideSchedule
                } else {
                    LockNeeds::Open { until: None }
                }
            }
        }
    }

    /// Every step of opening this lock, in the order of its kinds.
    pub fn steps(&self, now: Timestamp, in_force: bool) -> Vec<LockStep> {
        self.kinds
            .iter()
            .map(|k| {
                let step = LockStep::new(k.step());
                match k {
                    LockKind::Code { .. } | LockKind::Friend | LockKind::Password { .. } => {
                        let step = LockStep {
                            length: match k {
                                LockKind::Code { length } => Some(*length),
                                _ => None,
                            },
                            ..step
                        };
                        match self.state.satisfied.get(&k.step()) {
                            Some(t) if now < plus(*t, STEP_WINDOW_SECS) => {
                                step.done(Some(plus(*t, STEP_WINDOW_SECS)))
                            }
                            _ => step.needs(StepNeeds::Proof, None),
                        }
                    }
                    LockKind::Cooldown { wait_secs, .. } => {
                        let step = LockStep {
                            wait_secs: Some(*wait_secs),
                            ..step
                        };
                        match self.cooldown(now) {
                            Some((Cooldown::Open(closes), _)) => step.done(Some(closes)),
                            Some((Cooldown::Waiting(ready), _)) => {
                                step.needs(StepNeeds::Wait, Some(ready))
                            }
                            _ => step.needs(StepNeeds::Start, None),
                        }
                    }
                    LockKind::Until { at } => {
                        if now >= *at {
                            step.done(None)
                        } else {
                            step.needs(StepNeeds::Wait, Some(*at))
                        }
                    }
                    LockKind::Restart => {
                        if self.state.restarted {
                            step.done(None)
                        } else {
                            step.needs(StepNeeds::Restart, None)
                        }
                    }
                    LockKind::OutsideSchedule => {
                        if in_force {
                            step.needs(StepNeeds::OutsideSchedule, None)
                        } else {
                            step.done(None)
                        }
                    }
                }
            })
            .collect()
    }

    /// Restart locks: remember the boot they closed in, and open once the
    /// boot changes.
    pub fn note_boot(&mut self, boot: &str) -> bool {
        if !self.has(StepKind::Restart) || self.state.restarted {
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

    /// Open for the short window, whatever the steps (a single proof on a
    /// one-kind lock, or the friend password as a master key).
    pub fn open_for_window(&mut self, now: Timestamp) {
        self.state.open_until = now
            .checked_add(SignedDuration::from_secs(UNLOCK_WINDOW_SECS))
            .ok();
        self.state.satisfied.clear();
    }

    /// Record a proof step (code, friend password, own password) as given.
    pub fn record(&mut self, step: StepKind, now: Timestamp) {
        if step.takes_proof() && self.has(step) {
            self.state.satisfied.insert(step, now);
        }
    }

    /// Open the lock if every step is satisfied right now. True if it is
    /// open afterwards. With proof steps it opens for the short window (cut
    /// short when a cooldown's open period ends first) and the given
    /// proofs are used up; without, it is open anyway while its time steps
    /// hold.
    pub fn try_open(&mut self, now: Timestamp, in_force: bool) -> bool {
        if matches!(self.needs_at(now, in_force), LockNeeds::Open { .. }) {
            return true;
        }
        if !self.takes_proofs() || !self.steps(now, in_force).iter().all(|s| s.done) {
            return false;
        }
        let mut until = plus(now, UNLOCK_WINDOW_SECS);
        if let Some((Cooldown::Open(closes), _)) = self.cooldown(now) {
            until = until.min(closes);
        }
        self.state.open_until = Some(until);
        self.state.satisfied.clear();
        true
    }

    /// Start a cooldown, unless one is already running or finished-and-open.
    pub fn start_cooldown(&mut self, now: Timestamp) -> Result<(), PolicyError> {
        let Some((state, _)) = self.cooldown(now) else {
            return Err(PolicyError::Lock("this lock has no cooldown".into()));
        };
        if self.state.open_until.is_some_and(|t| now < t) {
            return Ok(());
        }
        if matches!(state, Cooldown::Start) {
            self.state.cooldown_started = Some(now);
        }
        Ok(())
    }

    /// Close the lock again immediately (e.g. after the change was made).
    /// Given proofs and a running cooldown are forgotten too.
    pub fn relock(&mut self) {
        self.state = LockState::default();
    }

    /// True if replacing kind `old` by `new` makes it at least as strong.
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

    /// The same kinds with the same parameters, in any order.
    pub fn same_kinds(a: &Self, b: &Self) -> bool {
        a.kinds.len() == b.kinds.len() && a.kinds.iter().all(|k| b.kinds.contains(k))
    }

    /// Replacing `old` by `new` keeps it at least as strong, flags included:
    /// every kind of `old` is still there, as strong or stronger. Extra
    /// kinds only add steps.
    pub fn stronger_or_equal(new: &Self, old: &Self) -> bool {
        old.kinds.iter().all(|o| {
            new.kind(o.step())
                .is_some_and(|n| Self::is_at_least_as_strong(n, o))
        }) && (new.hold_while_active || !old.hold_while_active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn t(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    fn lock(kinds: Vec<LockKind>) -> Lock {
        Lock::with_kinds(kinds).unwrap_or_else(|e| unreachable!("{e}"))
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
    fn single_proof_through_steps_is_the_same_window() {
        let mut l = lock(vec![LockKind::Friend]);
        l.record(StepKind::Friend, t(0));
        assert!(l.try_open(t(0), false));
        assert_eq!(l.state.open_until, Some(t(UNLOCK_WINDOW_SECS)));
        assert!(l.state.satisfied.is_empty());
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

    #[test]
    fn validation() {
        assert!(Lock::with_kinds(vec![]).is_err());
        assert!(Lock::with_kinds(vec![LockKind::Friend, LockKind::Friend]).is_err());
        assert!(
            Lock::with_kinds(vec![
                LockKind::Code { length: 8 },
                LockKind::Code { length: 16 }
            ])
            .is_err()
        );
        let all = vec![
            LockKind::Code { length: 8 },
            LockKind::Cooldown {
                wait_secs: 60,
                relock_secs: 60,
            },
            LockKind::Until { at: t(10) },
            LockKind::Friend,
            LockKind::Restart,
            LockKind::OutsideSchedule,
            LockKind::Password {
                phc: "x".into(),
                new_password: None,
            },
        ];
        assert!(Lock::with_kinds(all).is_ok());
        assert!(
            Lock::with_kinds(vec![
                LockKind::Friend,
                LockKind::Cooldown {
                    wait_secs: 0,
                    relock_secs: 60
                }
            ])
            .is_err()
        );
    }

    #[test]
    fn json_compat() {
        // Old shape: `kind` only.
        let old: Lock = serde_json::from_str(r#"{"kind":{"type":"code","length":32}}"#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(old.kinds, vec![LockKind::Code { length: 32 }]);
        // Written with both; the first is `kind`.
        let l = lock(vec![
            LockKind::Friend,
            LockKind::Cooldown {
                wait_secs: 1800,
                relock_secs: 3600,
            },
        ]);
        let s = serde_json::to_string(&l).unwrap_or_default();
        assert_eq!(
            s,
            r#"{"kinds":[{"type":"friend"},{"type":"cooldown","wait_secs":1800,"relock_secs":3600}],"kind":{"type":"friend"},"state":{}}"#
        );
        let back: Lock = serde_json::from_str(&s).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back, l);
        // `kinds` alone.
        let k: Lock = serde_json::from_str(
            r#"{"kinds":[{"type":"restart"},{"type":"friend"}],"hold_while_active":true}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(k.kinds.len(), 2);
        assert!(k.hold_while_active);
        // Disagreeing, empty, missing, duplicated: refused.
        for bad in [
            r#"{"kinds":[{"type":"friend"}],"kind":{"type":"restart"}}"#,
            r#"{"kinds":[]}"#,
            r#"{"state":{}}"#,
            r#"{"kinds":[{"type":"friend"},{"type":"friend"}]}"#,
        ] {
            assert!(serde_json::from_str::<Lock>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn combined_needs_every_step_at_once() {
        let mut l = lock(vec![
            LockKind::Friend,
            LockKind::Cooldown {
                wait_secs: 600,
                relock_secs: 3600,
            },
            LockKind::Code { length: 8 },
        ]);
        assert_eq!(l.needs(t(0)), LockNeeds::Steps);
        assert!(l.start_cooldown(t(0)).is_ok());
        l.record(StepKind::Friend, t(0));
        l.record(StepKind::Code, t(1));
        // Proofs given, cooldown still running: closed.
        assert!(!l.try_open(t(2), false));
        let steps = l.steps(t(2), false);
        assert!(steps[0].done);
        assert_eq!(steps[0].until, Some(t(STEP_WINDOW_SECS)));
        assert_eq!(steps[1].needs, Some(StepNeeds::Wait));
        assert_eq!(steps[1].until, Some(t(600)));
        assert!(steps[2].done);
        // The friend proof ran out by the time the cooldown ended.
        assert!(!l.try_open(t(STEP_WINDOW_SECS), false));
        assert!(!l.is_open(t(STEP_WINDOW_SECS)));
        // Give it again: opens for the window.
        l.record(StepKind::Friend, t(STEP_WINDOW_SECS));
        assert!(l.try_open(t(STEP_WINDOW_SECS), false));
        assert!(l.is_open(t(STEP_WINDOW_SECS + UNLOCK_WINDOW_SECS - 1)));
        assert!(!l.is_open(t(STEP_WINDOW_SECS + UNLOCK_WINDOW_SECS)));
        // Proofs were used up.
        assert!(l.state.satisfied.is_empty());
        // Relocking forgets everything.
        l.record(StepKind::Friend, t(2000));
        l.relock();
        assert_eq!(l.state, LockState::default());
    }

    #[test]
    fn combined_window_ends_with_the_cooldown() {
        let mut l = lock(vec![
            LockKind::Password {
                phc: "x".into(),
                new_password: None,
            },
            LockKind::Cooldown {
                wait_secs: 60,
                relock_secs: 100,
            },
        ]);
        assert!(l.start_cooldown(t(0)).is_ok());
        l.record(StepKind::Password, t(120));
        assert!(l.try_open(t(120), false));
        // The cooldown closes at 160, before the 5-minute window.
        assert!(l.is_open(t(159)));
        assert!(!l.is_open(t(160)));
    }

    #[test]
    fn combined_time_steps_open_by_themselves() {
        let mut l = lock(vec![LockKind::Until { at: t(100) }, LockKind::Restart]);
        l.note_boot("a");
        assert!(!l.is_open(t(200)));
        l.note_boot("b");
        assert!(!l.is_open(t(50)));
        assert_eq!(l.needs(t(200)), LockNeeds::Open { until: None });
        // An outside-schedule step depends on the item.
        let s = lock(vec![
            LockKind::Until { at: t(100) },
            LockKind::OutsideSchedule,
        ]);
        assert!(!s.is_open(t(200)));
        assert_eq!(s.needs_at(t(200), false), LockNeeds::Open { until: None });
        assert_eq!(s.needs_at(t(200), true), LockNeeds::Steps);
    }

    #[test]
    fn proofs_for_missing_kinds_are_not_recorded() {
        let mut l = lock(vec![LockKind::Friend, LockKind::Restart]);
        l.record(StepKind::Code, t(0));
        l.record(StepKind::Restart, t(0));
        assert!(l.state.satisfied.is_empty());
    }

    #[test]
    fn combined_strength() {
        let code8 = LockKind::Code { length: 8 };
        let code16 = LockKind::Code { length: 16 };
        let cd = |w, r| LockKind::Cooldown {
            wait_secs: w,
            relock_secs: r,
        };
        let s = |new: Vec<LockKind>, old: Vec<LockKind>| {
            Lock::stronger_or_equal(&lock(new), &lock(old))
        };
        // Adding a kind tightens; removing loosens.
        assert!(s(
            vec![code8.clone(), LockKind::Friend],
            vec![code8.clone()]
        ));
        assert!(!s(
            vec![code8.clone()],
            vec![code8.clone(), LockKind::Friend]
        ));
        // Per-kind rules.
        assert!(s(
            vec![LockKind::Friend, code16.clone()],
            vec![code8.clone(), LockKind::Friend]
        ));
        assert!(!s(
            vec![LockKind::Friend, code8.clone()],
            vec![code16, LockKind::Friend]
        ));
        assert!(s(vec![cd(120, 60), code8.clone()], vec![cd(60, 60)]));
        assert!(!s(vec![cd(30, 60), code8.clone()], vec![cd(60, 60)]));
        // Replacing a kind by another loosens.
        assert!(!s(vec![LockKind::Friend], vec![code8]));
        // Order does not matter.
        assert!(Lock::same_kinds(
            &lock(vec![LockKind::Friend, LockKind::Restart]),
            &lock(vec![LockKind::Restart, LockKind::Friend])
        ));
    }

    // ---- Properties.

    /// One of each type, with a few parameter choices.
    fn arb_kind() -> impl Strategy<Value = LockKind> {
        prop_oneof![
            prop_oneof![Just(8u16), Just(16), Just(64)]
                .prop_map(|length| LockKind::Code { length }),
            (
                prop_oneof![Just(60u64), Just(600), Just(1800)],
                prop_oneof![Just(60u64), Just(600), Just(3600)]
            )
                .prop_map(|(wait_secs, relock_secs)| LockKind::Cooldown {
                    wait_secs,
                    relock_secs
                }),
            prop_oneof![Just(100i64), Just(1000), Just(5000)]
                .prop_map(|s| LockKind::Until { at: t(s) }),
            Just(LockKind::Friend),
            Just(LockKind::Restart),
            Just(LockKind::OutsideSchedule),
            prop_oneof![Just("a"), Just("b")].prop_map(|p| LockKind::Password {
                phc: p.into(),
                new_password: None
            }),
        ]
    }

    fn arb_lock() -> impl Strategy<Value = Lock> {
        (proptest::collection::vec(arb_kind(), 1..=7), any::<bool>()).prop_map(|(ks, hold)| {
            let mut kinds: Vec<LockKind> = Vec::new();
            for k in ks {
                if !kinds.iter().any(|o| o.step() == k.step()) {
                    kinds.push(k);
                }
            }
            let mut l = lock(kinds);
            l.hold_while_active = hold;
            l
        })
    }

    /// What someone trying to open a lock can do: type codes up to a
    /// length, know the friend password and/or one lock password, be
    /// willing to wait, restart the computer, act while the rule is in
    /// force or not, and needs it open for some time.
    #[derive(Debug, Clone)]
    struct Power {
        code_len: u16,
        friend: bool,
        password: Option<&'static str>,
        /// Seconds from now until they try (and how long they will wait
        /// for a cooldown before that).
        patience: i64,
        restarted: bool,
        in_force: bool,
        needs_open_secs: u64,
    }

    fn arb_power() -> impl Strategy<Value = Power> {
        (
            prop_oneof![Just(0u16), Just(8), Just(16), Just(64)],
            any::<bool>(),
            prop_oneof![Just(None), Just(Some("a")), Just(Some("b"))],
            prop_oneof![
                Just(0i64),
                Just(60),
                Just(600),
                Just(1000),
                Just(1800),
                Just(6000)
            ],
            any::<bool>(),
            any::<bool>(),
            prop_oneof![Just(0u64), Just(60), Just(600), Just(3600)],
        )
            .prop_map(
                |(code_len, friend, password, patience, restarted, in_force, needs_open_secs)| {
                    Power {
                        code_len,
                        friend,
                        password,
                        patience,
                        restarted,
                        in_force,
                        needs_open_secs,
                    }
                },
            )
    }

    /// Can they open it within their patience (starting cooldowns when it
    /// suits them), for as long as they need? Every kind must allow it.
    fn can_open(l: &Lock, p: &Power) -> bool {
        l.kinds.iter().all(|k| match k {
            LockKind::Code { length } => *length <= p.code_len,
            LockKind::Friend => p.friend,
            LockKind::Password { phc, .. } => p.password == Some(phc.as_str()),
            LockKind::Until { at } => *at <= t(p.patience),
            LockKind::Restart => p.restarted,
            LockKind::OutsideSchedule => !p.in_force,
            LockKind::Cooldown {
                wait_secs,
                relock_secs,
            } => {
                i64::try_from(*wait_secs).unwrap_or(i64::MAX) <= p.patience
                    && *relock_secs >= p.needs_open_secs
            }
        })
    }

    /// Run the real state machine: start the cooldown at the right moment,
    /// restart, give every proof they have at the moment of trying, and
    /// try to open.
    fn really_opens(l: &Lock, p: &Power) -> bool {
        let mut l = l.clone();
        l.note_boot("a");
        let at = t(p.patience);
        if let Some(LockKind::Cooldown { wait_secs, .. }) = l.kind(StepKind::Cooldown).cloned() {
            let start = at.checked_sub(secs(wait_secs)).unwrap_or(at).max(t(0));
            if l.start_cooldown(start).is_err() {
                return false;
            }
        }
        if p.restarted {
            l.note_boot("b");
        }
        for k in l.kinds.clone() {
            let ok = match &k {
                LockKind::Code { length } => *length <= p.code_len,
                LockKind::Friend => p.friend,
                LockKind::Password { phc, .. } => p.password == Some(phc.as_str()),
                _ => false,
            };
            if ok {
                l.record(k.step(), at);
            }
        }
        l.try_open(at, p.in_force)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(600))]

        /// The state machine opens exactly when every step can be done
        /// (ignoring how long it stays open).
        #[test]
        fn opens_iff_every_step_is_done(l in arb_lock(), p in arb_power()) {
            let p = Power { needs_open_secs: 0, ..p };
            prop_assert_eq!(really_opens(&l, &p), can_open(&l, &p), "{:?}", l.kinds);
        }

        /// A change classed as at least as strong never lets someone open
        /// a lock they could not open before.
        #[test]
        fn stronger_never_opens_more(old in arb_lock(), new in arb_lock(), p in arb_power()) {
            if Lock::stronger_or_equal(&new, &old) && can_open(&new, &p) {
                prop_assert!(can_open(&old, &p), "{:?} -> {:?}", old.kinds, new.kinds);
            }
        }

        /// Adding a kind is always at least as strong; dropping one never is.
        #[test]
        fn adding_tightens_removing_loosens(l in arb_lock(), k in arb_kind()) {
            if !l.has(k.step()) && l.kinds.len() < MAX_LOCK_KINDS {
                let mut more = l.clone();
                more.kinds.push(k);
                prop_assert!(Lock::stronger_or_equal(&more, &l));
                prop_assert!(!Lock::stronger_or_equal(&l, &more));
            }
        }

        /// JSON round trip, and old readers see the first kind.
        #[test]
        fn json_round_trip(l in arb_lock()) {
            let v = serde_json::to_value(&l).unwrap_or_default();
            let first = serde_json::to_value(&l.kinds[0]).ok();
            prop_assert_eq!(v.get("kind"), first.as_ref());
            let back: Lock = serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"));
            prop_assert_eq!(back, l);
        }
    }
}
