//! Pure policy logic for Stillwater.
//!
//! Nothing in this crate performs I/O or reads the system clock: every
//! function that depends on time takes the current instant as an argument.
//! That keeps the rules, schedules, allowances, locks and the
//! "can only tighten" authorisation fully unit-testable.

pub mod allowance;
pub mod apps;
pub mod authz;
pub mod clock;
pub mod engine;
pub mod item;
pub mod lock;
pub mod place;
pub mod schedule;
pub mod web;

pub use allowance::{Allowance, ItemUsage, UsageLedger};
pub use apps::{AppPattern, ProcInfo};
pub use authz::{Change, classify_item_update, classify_settings_update};
pub use clock::TrustedClock;
pub use engine::{Evaluation, ItemStatus, PresetLibrary, evaluate};
pub use item::{BlockItem, ItemId, ItemKind, Settings, State, WebRules};
pub use lock::{Lock, LockKind, LockState, LockStep, StepKind};
pub use place::{Here, NetworkId, PlaceMode, Places};
pub use schedule::{Schedule, TimeRange, WeekSchedule};
pub use web::{Page, WebPattern};

/// Errors produced while parsing or validating user-supplied policy.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PolicyError {
    #[error("invalid website pattern {0:?}: {1}")]
    WebPattern(String, String),
    #[error("invalid app pattern {0:?}: {1}")]
    AppPattern(String, String),
    #[error("invalid time range: {0}")]
    TimeRange(String),
    #[error("invalid lock: {0}")]
    Lock(String),
    #[error("invalid item: {0}")]
    Item(String),
}
