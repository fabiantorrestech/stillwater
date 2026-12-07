//! Persistence of the policy (`state.json`) and of runtime counters
//! (`runtime.json`: usage and the clock's high-water mark).

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use stillwater_core::allowance::UsageLedger;
use stillwater_core::item::{STATE_VERSION, State};
use stillwater_sys::fsutil::atomic_write;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Runtime {
    #[serde(default)]
    pub clock_high_water: Option<jiff::Timestamp>,
    #[serde(default)]
    pub usage: UsageLedger,
    /// Pauses taken on `pause_day` (local date), for the daily limit.
    #[serde(default)]
    pub pause_day: Option<jiff::civil::Date>,
    #[serde(default)]
    pub pauses: u32,
    /// When each item last turned itself on (autostart).
    #[serde(default)]
    pub autostarted: std::collections::BTreeMap<stillwater_core::item::ItemId, jiff::Timestamp>,
    /// The sign-in (X cookie file and its time) autostarts last ran for.
    #[serde(default)]
    pub signin_key: Option<String>,
    /// A device block (kept across restarts: a shutdown block must hold
    /// after the next boot).
    #[serde(default)]
    pub device: Option<crate::device::DeviceBlock>,
    #[serde(default)]
    pub device_trial_done: bool,
    /// Seconds each item with earned breaks was in force on a local day.
    #[serde(default)]
    pub in_force:
        std::collections::BTreeMap<stillwater_core::item::ItemId, (jiff::civil::Date, u64)>,
    /// Breaks taken per item on a local day.
    #[serde(default)]
    pub breaks: std::collections::BTreeMap<stillwater_core::item::ItemId, (jiff::civil::Date, u32)>,
    /// Switched-off items that turn back on at set times: when each was
    /// switched off (or first seen off).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub switched_off: std::collections::BTreeMap<stillwater_core::item::ItemId, jiff::Timestamp>,
}

#[derive(Debug, Clone)]
pub struct Store {
    pub dir: PathBuf,
}

fn load_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> io::Result<T> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {e}", path.display()),
            )
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

fn save_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    atomic_write(path, &bytes, 0o600)
}

impl Store {
    pub fn state_path(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    /// Load the policy. A corrupt file is moved aside (never silently
    /// dropped) and the daemon refuses to start, because starting empty
    /// would silently lift every block.
    pub fn load_state(&self) -> io::Result<State> {
        let mut s: State = load_json(&self.state_path())?;
        if s.version > STATE_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("state.json version {} is newer than this daemon", s.version),
            ));
        }
        s.migrate();
        Ok(s)
    }

    pub fn save_state(&self, s: &State) -> io::Result<()> {
        save_json(&self.state_path(), s)
    }

    pub fn load_runtime(&self) -> Runtime {
        load_json(&self.dir.join("runtime.json")).unwrap_or_default()
    }

    pub fn save_runtime(&self, r: &Runtime) -> io::Result<()> {
        save_json(&self.dir.join("runtime.json"), r)
    }
}
