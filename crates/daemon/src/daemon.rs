//! The daemon's brain: request handling and the enforcement tick. All I/O
//! goes through `stillwater-sys` backends, so this is tested with fakes.

use std::collections::{BTreeMap, BTreeSet};

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, Zoned};
use nix::sys::signal::Signal;
use rand::Rng;
use stillwater_core::authz::{Change, classify_item_update, classify_settings_update};
use stillwater_core::engine::{self, Evaluation, PresetLibrary};
use stillwater_core::item::{BlockItem, ItemId, Settings, State};
use stillwater_core::lock::{Lock, LockKind, LockNeeds, StepKind};
use stillwater_core::{ProcInfo, TrustedClock};
use stillwater_proto::watch::{ExtensionReport, FromWatch, Snapshot, ToWatch};
use stillwater_proto::{
    BACKUP_FORMAT, BACKUP_VERSION, Backup, ErrorCode, ItemView, LockTarget, Proof, Reply, Request,
    Response, StatusView, UnlockInfo, UnlockStep,
};
use stillwater_sys::clock::ClockSource;
use stillwater_sys::hosts::{self, HostsBackend};
use stillwater_sys::procs::ProcessTable;
use tracing::{info, warn};

use crate::secrets::{FriendSecret, SecretError};
use crate::session::{self, Display};
use crate::store::{Runtime, Store};

/// "Where": items that depend on the network.
mod places;

/// Seconds between SIGTERM and SIGKILL for a blocked app.
const KILL_GRACE_SECS: i64 = 3;
/// How long an issued unlock code stays valid.
const CODE_TTL_SECS: i64 = 10 * 60;
/// Finished items are cleaned up after this long.
const FINISHED_RETENTION_HOURS: i64 = 24;
const MAX_PAUSE_MINUTES: u32 = 24 * 60;
/// Code characters, without look-alikes (0/O, 1/l/I).
const CODE_CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";

/// Root processes closed when nuclear mode starts (if they belong to the
/// owner's login session).
const ROOT_SHELLS: &[&str] = &[
    "bash", "sh", "dash", "zsh", "fish", "tcsh", "ksh", "sudo", "su", "sudo-rs", "su-rs", "doas",
];

/// Processes that are never killed, whatever the rules say.
const PROTECTED_COMMS: &[&str] = &[
    "systemd",
    "Xorg",
    "Xwayland",
    "cinnamon",
    "cinnamon-session",
    "cinnamon-launch",
    "csd-power",
    "lightdm",
    "dbus-daemon",
    "pipewire",
    "wireplumber",
    "pulseaudio",
    "nemo-desktop",
    "stillwaterd",
    "stillwater-watch",
    "stillwaterctl",
    "stillwater-ui",
    "sudo",
    "login",
    "sshd",
];

/// Each of your lists is valid and has a name of its own (two with one
/// name would overwrite each other's downloads).
fn check_custom_lists(
    lists: &std::collections::BTreeSet<stillwater_core::item::CustomList>,
) -> Result<(), (ErrorCode, String)> {
    let mut names = std::collections::BTreeSet::new();
    for l in lists {
        l.validate().map_err(|e| bad(e.to_string()))?;
        if !names.insert(l.name.as_str()) {
            return Err(bad(format!(
                "two of your lists are called {:?}; give one another name",
                l.name
            )));
        }
    }
    Ok(())
}

/// A process that is never killed: one of the protected names, and really
/// that program (installed in a system folder under that name), not
/// something renamed or linked to look like it.
fn is_protected(p: &ProcInfo) -> bool {
    let comm = p.comm.as_str();
    if !PROTECTED_COMMS.contains(&comm) {
        return false;
    }
    let Some(exe) = p.exe.as_deref().map(|e| e.trim_end_matches(" (deleted)")) else {
        return false;
    };
    let system = ["/usr/", "/bin/", "/sbin/", "/lib/", "/lib64/"]
        .iter()
        .any(|d| exe.starts_with(d));
    let base = exe.rsplit('/').next().unwrap_or(exe);
    // Stillwater's window is a Python script: its program is Python.
    let same = base == comm
        || (comm.len() == 15 && base.starts_with(comm))
        || (comm.starts_with("stillwater") && base.starts_with("python"));
    system && same
}

pub struct Backends {
    pub hosts: Box<dyn HostsBackend>,
    pub procs: Box<dyn ProcessTable>,
    pub clock: Box<dyn ClockSource>,
    pub notifier: Box<dyn stillwater_sys::notify::Notifier>,
    /// Browser policies, firewall table, resolver; `None` in tests and
    /// unprivileged runs.
    pub sysconf: Option<crate::sysconfig::SystemConfig>,
    /// Which network the computer is on.
    pub net: Box<dyn stillwater_sys::netid::NetworkProbe>,
}

impl std::fmt::Debug for Backends {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backends").finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct PendingCode {
    code: String,
    expires: Timestamp,
}

#[derive(Debug)]
pub struct Daemon {
    state: State,
    runtime: Runtime,
    store: Store,
    presets: PresetLibrary,
    friend: FriendSecret,
    clock: TrustedClock,
    tz: TimeZone,
    backends: Backends,
    pending_codes: BTreeMap<LockTarget, PendingCode>,
    /// Breaks asked for from block pages, for the tray to pick up.
    break_asks: BTreeMap<ItemId, Timestamp>,
    /// Password locks: no new guess before this time after a wrong one.
    password_wait: Option<Timestamp>,
    /// Wrong lock passwords in a row (any lock): each doubles the wait.
    password_failures: u32,
    /// Codes handed out for breaks, by item.
    break_codes: BTreeMap<ItemId, PendingCode>,
    /// pid → when to escalate to SIGKILL.
    terminating: BTreeMap<i32, Timestamp>,
    hosts_entries: usize,
    /// Bumped on every policy change; part of the hosts cache key.
    state_rev: u64,
    /// (cache key, hosts fingerprint after our last sync).
    hosts_synced: Option<(HostsKey, Option<(u64, i128)>)>,
    last_runtime_save: Option<Timestamp>,
    /// Users allowed to talk to the daemon besides root.
    owner_uid: u32,
    watch: WatchState,
    sysconf_ticks: u64,
    sysconf_rev: u64,
    guard: crate::guard::BrowserGuard,
    /// Items already warned about an upcoming block.
    warned: BTreeSet<ItemId>,
    /// Last status of Pomodoro items, to announce phase changes.
    cycle_status: BTreeMap<ItemId, u8>,
    /// Downloaded blocklists.
    lists: crate::lists::Lists,
    /// Where presets are loaded from, lowest priority first. Empty: never
    /// reloaded (tests).
    preset_dirs: Vec<std::path::PathBuf>,
    /// Bumped whenever presets are reloaded; sent to the watcher.
    presets_rev: u64,
    /// This boot's id (`/proc/sys/kernel/random/boot_id`), for restart locks.
    pub boot_id: Option<String>,
    /// The day old statistics were last cleaned up.
    stats_pruned: Option<jiff::civil::Date>,
    /// Web-engine check per pid: (app name, engine) or none.
    web_engines: std::collections::HashMap<i32, Option<(String, &'static str)>>,
    /// Apps already warned about (web engines, browsers, tamper tools).
    protect_warned: BTreeSet<String>,
    /// Apps with a web engine seen lately, for the UI.
    web_apps_seen: BTreeSet<String>,
    /// When in-force time was last counted (earned breaks).
    last_counted: Option<Timestamp>,
    /// The previous tick's time: a long gap means the computer slept.
    last_tick: Option<Timestamp>,
    /// When a shutdown device block powers the computer off (not kept:
    /// after a boot the grace period starts again).
    poweroff_at: Option<Timestamp>,
    /// Apps paused behind a gentle prompt, by item.
    held: BTreeMap<ItemId, HeldApps>,
    /// Saved networks and where the computer is.
    places: places::PlaceState,
    /// When use of each rule was last counted (from the watcher's usage
    /// reports; not kept across restarts).
    last_used: BTreeMap<ItemId, Timestamp>,
}

/// Daemon-side state of the watcher link.
#[derive(Debug, Default)]
pub struct WatchState {
    pub watcher_uid: Option<u32>,
    pub run_dir: std::path::PathBuf,
    pub tx: Option<tokio::sync::watch::Sender<Vec<ToWatch>>>,
    last_key: Option<(u64, Vec<(ItemId, stillwater_core::ItemStatus)>)>,
    display: Option<Display>,
    ticks: u64,
    pub extensions: Vec<ExtensionReport>,
    /// When `extensions` arrived.
    pub extensions_at: Option<Timestamp>,
    pub connected: bool,
    /// Browsers whose extension was last seen without private-window access.
    incognito_missing: std::collections::BTreeSet<String>,
    /// Version of the extension Stillwater installed.
    pub extension_version: Option<String>,
    /// (browser, version) pairs already told to restart for an update.
    stale_warned: std::collections::BTreeSet<(String, String)>,
}

impl WatchState {
    pub fn new(
        watcher_uid: Option<u32>,
        run_dir: std::path::PathBuf,
        tx: tokio::sync::watch::Sender<Vec<ToWatch>>,
    ) -> Self {
        Self {
            watcher_uid,
            run_dir,
            tx: Some(tx),
            ..Self::default()
        }
    }
}

type Res = Result<Reply, (ErrorCode, String)>;

/// What the hosts section depends on: the policy revision and which items
/// are blocking right now.
type HostsKey = (u64, Vec<ItemId>);

fn bad(msg: impl Into<String>) -> (ErrorCode, String) {
    (ErrorCode::BadRequest, msg.into())
}

fn locked(what: &str) -> (ErrorCode, String) {
    (
        ErrorCode::Locked,
        format!("{what} is locked; unlock it first (stillwaterctl unlock)"),
    )
}

/// Notification key shared by the "allow in private windows" notes.
const INCOGNITO_NOTE: &str = "incognito";
const DEVICE_NOTE: &str = "device";
/// A locked Writer session can't be ended earlier than this.
const WRITER_MIN_MINUTES: i64 = 5;
/// Shown instead of a password lock's hash.
const HIDDEN_PHC: &str = "hidden";

fn hide_phc(lock: &mut Option<Lock>) {
    if let Some(LockKind::Password { phc, .. }) =
        lock.as_mut().and_then(|l| l.kind_mut(StepKind::Password))
    {
        HIDDEN_PHC.clone_into(phc);
    }
}

/// A client echoes the hidden marker back: put the real hash back.
fn restore_phc(new: &mut Option<Lock>, old: Option<&Lock>) {
    if let (
        Some(LockKind::Password {
            phc,
            new_password: None,
        }),
        Some(LockKind::Password { phc: old_phc, .. }),
    ) = (
        new.as_mut().and_then(|l| l.kind_mut(StepKind::Password)),
        old.and_then(|l| l.kind(StepKind::Password)),
    ) && phc == HIDDEN_PHC
    {
        phc.clone_from(old_phc);
    }
}

/// A lock-until in the past is satisfied anyway: drop it (and the lock, if
/// it was its only kind).
fn drop_past_until(lock: &mut Option<Lock>, now: Timestamp) {
    if let Some(l) = lock
        && l.until_at().is_some_and(|at| at <= now)
        // "Never while in force" on a lock that is only the until: the
        // until is what carries it, so it stays.
        && !(l.hold_while_active && l.kinds.len() == 1)
    {
        l.kinds.retain(|k| k.step() != StepKind::Until);
        if l.kinds.is_empty() {
            *lock = None;
        }
    }
}

fn from_secret(e: &SecretError) -> (ErrorCode, String) {
    match e {
        SecretError::Wrong => (ErrorCode::WrongProof, e.to_string()),
        SecretError::LockedOut(_) => (ErrorCode::RateLimited, e.to_string()),
        SecretError::TooShort
        | SecretError::TooLong
        | SecretError::BadLength
        | SecretError::NotSet => (ErrorCode::BadRequest, e.to_string()),
        SecretError::Io(_) | SecretError::Hash(_) => (ErrorCode::Internal, e.to_string()),
    }
}

/// After a prompt's wait, how long it stays usable before starting over.
const PROMPT_GRACE_SECS: i64 = 30 * 60;
/// An app is held (paused) behind a prompt only if the wait is this short;
/// longer waits close it with a notice instead.
const HOLD_MAX_WAIT_SECS: i64 = 5 * 60;
/// Held apps are closed if no Stillwater window picks up the question in
/// this time (the tray is not running).
const HOLD_ACK_SECS: i64 = 15;

/// Apps paused behind one item's prompt.
#[derive(Debug, Clone)]
struct HeldApps {
    pids: BTreeMap<i32, HeldPid>,
    app: String,
    since: Timestamp,
    /// A Stillwater window opened the question.
    acked: bool,
    /// A terminal program: closed rather than paused; the question stays
    /// until it is answered, dismissed or times out.
    closed: bool,
    /// A terminal program left running (the watcher keeps its window out
    /// of reach); the question stays like for `closed`.
    terminal: bool,
}

/// One paused process.
#[derive(Debug, Clone, Copy)]
struct HeldPid {
    /// Start time when it was paused, to tell a reused pid apart.
    start: Option<u64>,
    /// Times it was found running again and paused once more.
    restopped: u32,
    /// Seen stopped at least once. A stop takes effect asynchronously, so
    /// until then "running" means the pause hasn't landed yet, not that
    /// someone continued it.
    seen_stopped: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldState {
    Stopped,
    /// In uninterruptible sleep: the pause takes effect when it wakes.
    Waiting,
    /// Running again (continued by someone else, or not stopped yet).
    Running,
    /// Exited (or the pid now belongs to another process).
    Gone,
}

fn internal(e: impl std::fmt::Display) -> (ErrorCode, String) {
    (ErrorCode::Internal, e.to_string())
}

impl Daemon {
    pub fn new(
        store: Store,
        presets: PresetLibrary,
        owner_uid: u32,
        backends: Backends,
    ) -> std::io::Result<Self> {
        let state = store.load_state()?;
        let runtime = store.load_runtime();
        let friend = FriendSecret::load(&store.dir.join("secrets"));
        let clock = TrustedClock::new(runtime.clock_high_water);
        let places = places::PlaceState::load(&store.dir);
        let mut d = Self {
            state,
            runtime,
            store,
            presets,
            friend,
            clock,
            tz: TimeZone::system(),
            backends,
            pending_codes: BTreeMap::new(),
            break_codes: BTreeMap::new(),
            password_wait: None,
            password_failures: 0,
            break_asks: BTreeMap::new(),
            terminating: BTreeMap::new(),
            hosts_entries: 0,
            state_rev: 0,
            hosts_synced: None,
            last_runtime_save: None,
            owner_uid,
            watch: WatchState::default(),
            sysconf_ticks: 0,
            sysconf_rev: u64::MAX,
            guard: crate::guard::BrowserGuard::default(),
            warned: BTreeSet::new(),
            cycle_status: BTreeMap::new(),
            lists: crate::lists::Lists::disabled(),
            preset_dirs: Vec::new(),
            presets_rev: 0,
            stats_pruned: None,
            web_engines: std::collections::HashMap::new(),
            protect_warned: BTreeSet::new(),
            web_apps_seen: BTreeSet::new(),
            poweroff_at: None,
            last_tick: None,
            last_counted: None,
            boot_id: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .ok()
                .map(|s| s.trim().to_owned()),
            held: BTreeMap::new(),
            places,
            last_used: BTreeMap::new(),
        };
        d.runtime.usage.week = d.state.settings.week_start();
        // A gentle prompt's cooldown is now part of the re-entry wait.
        if d.state.fold_prompt_cooldowns() {
            info!("prompt cooldowns moved into re-entry waits");
            if let Err(e) = d.persist() {
                warn!(error = ?e, "could not save the state");
            }
        }
        d.reconcile_places();
        Ok(d)
    }

    /// Turn on list downloads; `dirs` are reloaded when a list changes.
    pub fn set_lists(&mut self, lists: crate::lists::Lists, dirs: Vec<std::path::PathBuf>) {
        self.lists = lists;
        self.preset_dirs = dirs;
    }

    fn reload_presets(&mut self) {
        if self.preset_dirs.is_empty() {
            return;
        }
        self.presets = stillwater_sys::presets::load(&self.preset_dirs);
        self.presets_rev = self.presets_rev.wrapping_add(1);
        // Rebuild hosts entries and resend the policy.
        self.state_rev = self.state_rev.wrapping_add(1);
        info!(presets = self.presets.len(), "website lists reloaded");
    }

    pub fn owner_uid(&self) -> u32 {
        self.owner_uid
    }

    pub fn set_watcher_connected(&mut self, on: bool) {
        self.watch.connected = on;
        if !on {
            self.watch.extensions.clear();
        }
        // Resend the snapshot to a new watcher.
        self.watch.last_key = None;
    }

    pub fn set_watch(&mut self, w: WatchState) {
        self.watch = w;
    }

    fn now(&mut self) -> Timestamp {
        let c = &self.backends.clock;
        let (wall, boot, synced) = (c.wall(), c.boottime(), c.ntp_synced());
        self.clock.observe(wall, boot, synced)
    }

    fn zoned(&self, t: Timestamp) -> Zoned {
        t.to_zoned(self.tz.clone())
    }

    pub fn refresh_timezone(&mut self) {
        self.tz = TimeZone::system();
    }

    fn evaluation(&self, now: Timestamp) -> Evaluation {
        if self.places.store.unavailable {
            // The saved networks can't be read right now: every rule that
            // depends on a network is in force everywhere until they can.
            let mut state = self.state.clone();
            for i in &mut state.items {
                if !i.places.is_anywhere() {
                    i.places.needs_networks = true;
                }
            }
            return stillwater_core::place::evaluate_here(
                &state,
                &self.runtime.usage,
                &self.zoned(now),
                &self.places.here,
            );
        }
        stillwater_core::place::evaluate_here(
            &self.state,
            &self.runtime.usage,
            &self.zoned(now),
            &self.places.here,
        )
    }

    fn persist(&mut self) -> Result<(), (ErrorCode, String)> {
        self.state_rev += 1;
        self.store.save_state(&self.state).map_err(internal)
    }

    // ------------------------------------------------------------------ requests

    pub fn handle(&mut self, req: Request) -> Response {
        let now = self.now();
        let result = self.dispatch(req, now);
        match result {
            Ok(r) => Response::ok(r),
            Err((code, msg)) => Response::err(code, msg),
        }
    }

    #[allow(clippy::too_many_lines)] // one arm per request
    fn dispatch(&mut self, req: Request, now: Timestamp) -> Res {
        match req {
            Request::Ping => Ok(Reply::Pong {
                version: env!("CARGO_PKG_VERSION").into(),
            }),
            Request::Status => Ok(Reply::Status(self.status(now))),
            Request::GetItem { id } => {
                let eval = self.evaluation(now);
                let item = self.state.item(id).ok_or_else(|| not_found(id))?;
                Ok(Reply::Item(self.view(item, &eval, now)))
            }
            Request::CreateItem { item } => self.create_item(item, now),
            Request::UpdateItem { item } => self.update_item(item, now),
            Request::DeleteItem { id } => self.delete_item(id, now),
            Request::RequestBreak { id } => self.request_break(id, now),
            Request::TakeBreak { id, code } => self.take_break(id, &code, now),
            Request::WriterDone { id } => {
                let item = self.state.item(id).ok_or_else(|| not_found(id))?;
                if !item.writer {
                    return Err(bad("not a Writer session"));
                }
                // The daemon can't count words; it at least holds a locked
                // session for its first minutes.
                if item.is_locked(now, &self.tz)
                    && item.created_at.is_some_and(|c| {
                        now.duration_since(c) < SignedDuration::from_mins(WRITER_MIN_MINUTES)
                    })
                {
                    return Err(locked("the Writer session (it runs at least 5 minutes)"));
                }
                self.state.items.retain(|i| i.id != id);
                self.runtime.usage.retain(|i| i != id);
                info!(%id, "writer goal met; session ended");
                self.persist()?;
                Ok(Reply::Done)
            }
            Request::Pause { id, minutes } => self.pause(id, minutes, now),
            Request::RequestUnlock { target, steps } => self.request_unlock(target, steps, now),
            Request::Unlock {
                target,
                proof,
                proofs,
            } => self.unlock(target, proof, proofs, now),
            Request::Relock { target } => {
                if let Some(l) = self.lock_mut(target)? {
                    l.relock();
                }
                self.persist()?;
                Ok(Reply::Done)
            }
            Request::GetSettings => {
                let mut settings = self.state.settings.clone();
                hide_phc(&mut settings.protection_lock);
                Ok(Reply::Settings { settings })
            }
            Request::UpdateSettings { settings } => self.update_settings(settings, now),
            Request::EmergencyStop { proof } => self.emergency_stop(proof.as_ref(), now),
            Request::SetFriendPassword { password, current } => {
                self.authorize_friend_change(current.as_deref(), now)?;
                self.friend.set(&password).map_err(|e| from_secret(&e))?;
                info!("friend password changed");
                Ok(Reply::Done)
            }
            Request::GenerateFriendPassword { length, current } => {
                self.authorize_friend_change(current.as_deref(), now)?;
                let password = FriendSecret::generate(length).map_err(|e| from_secret(&e))?;
                self.friend.set(&password).map_err(|e| from_secret(&e))?;
                info!(length, "friend password generated");
                Ok(Reply::GeneratedPassword { password })
            }
            Request::FriendStatus => Ok(Reply::FriendStatus {
                set: self.friend.is_set(),
                locked_out_until: self.friend.locked_out_until(now),
            }),
            Request::SetVisionApiKey { key } => {
                let key = key.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty());
                if key
                    .as_ref()
                    .is_some_and(|k| k.len() > 512 || k.chars().any(char::is_control))
                {
                    return Err(bad("that does not look like an API key"));
                }
                let sc = self
                    .backends
                    .sysconf
                    .as_mut()
                    .ok_or_else(|| bad("not available in this mode"))?;
                sc.set_vision_key(key.as_deref()).map_err(internal)?;
                info!(set = key.is_some(), "image filter API key changed");
                Ok(Reply::Done)
            }
            Request::Nuclear {
                minutes,
                harden_boot,
            } => self.nuclear(minutes, harden_boot, now),
            Request::Device { action, minutes } => self.start_device(action, minutes, now),
            Request::DeviceRelease { password } => {
                self.friend
                    .verify(&password, now)
                    .map_err(|e| from_secret(&e))?;
                if self.runtime.device.take().is_none() {
                    return Err(bad("no device block is running"));
                }
                self.runtime.device_trial_done = true;
                self.poweroff_at = None;
                self.save_runtime(now);
                warn!("device block released with the friend password");
                Ok(Reply::Done)
            }
            Request::NuclearRelease { password } => {
                self.friend
                    .verify(&password, now)
                    .map_err(|e| from_secret(&e))?;
                let sc = self
                    .backends
                    .sysconf
                    .as_mut()
                    .ok_or_else(|| bad("not available in this mode"))?;
                crate::nuclear::set_until(&sc.files, None).map_err(internal)?;
                warn!("nuclear mode released with the friend password");
                self.backends.notifier.notify(
                    "Admin rights are back",
                    "Nuclear mode was ended with the friend password.",
                    false,
                );
                Ok(Reply::Done)
            }
            Request::CanUninstall => {
                let reason = self.uninstall_blocker(now);
                Ok(Reply::CanUninstall {
                    allowed: reason.is_none(),
                    reason,
                })
            }
            Request::Export { password } => Ok(Reply::Backup {
                backup: self.export(now, password.as_deref())?,
            }),
            Request::Import {
                mut backup,
                replace,
                password,
                skip_networks,
            } => {
                // Networks first: a wrong password must change nothing.
                let notes =
                    self.import_networks(&mut backup, password.as_deref(), skip_networks)?;
                let mut reply = self.import(backup, replace, now)?;
                if let Reply::Imported { skipped, .. } = &mut reply {
                    skipped.extend(notes);
                }
                Ok(reply)
            }
            Request::ListNetworks { rescan, saved_only } => {
                Ok(self.list_networks(rescan, saved_only, now))
            }
            Request::SaveNetwork { key, label, add_to } => {
                self.save_network(&key, &label, add_to.as_ref(), now)
            }
            Request::RenameNetwork { id, label } => self.rename_network(&id, &label),
            Request::ForgetNetwork { id } => self.forget_network(&id, now),
            Request::OpenPrompt { id } => {
                if self
                    .state
                    .item(id)
                    .and_then(|i| i.prompt.as_ref())
                    .is_none()
                {
                    return Err(bad("this rule has no gentle prompt"));
                }
                if let Some(h) = self.held.get_mut(&id) {
                    h.acked = true;
                }
                Ok(Reply::Prompt {
                    wait_left_secs: self.open_prompt(id, now),
                })
            }
            Request::StartSession {
                id,
                minutes,
                intent,
            } => self.start_session(id, minutes, &intent, now),
            Request::StartRound { id } => {
                let item = self.state.item_mut(id).ok_or_else(|| not_found(id))?;
                let stillwater_core::Schedule::Cycle(c) = &mut item.schedule else {
                    return Err(bad("this rule is not a Pomodoro"));
                };
                if !c.start_round(now) {
                    return Err(bad("no round is waiting to start"));
                }
                // The whole cycle moved later; so does its end.
                // The whole cycle moved later; so does its end (and an
                // until-the-end lock).
                let end = c.end();
                if let Some(e) = item.ends_at {
                    if let Some(l) = &mut item.lock
                        && let Some(LockKind::Until { at }) = l.kind_mut(StepKind::Until)
                        && *at == e
                    {
                        *at = end;
                    }
                    item.ends_at = Some(end);
                }
                info!(%id, "pomodoro round started");
                self.persist()?;
                Ok(Reply::Done)
            }
            Request::DismissAppPrompt { id } => {
                self.close_held(id, now);
                Ok(Reply::Done)
            }
            Request::EndSession { id } => {
                self.runtime.usage.end_session(id, now);
                self.save_runtime(now);
                Ok(Reply::Done)
            }
            Request::Stats { days } => {
                let today = self.zoned(now).date();
                let from = today
                    .checked_sub(jiff::Span::new().days(i64::from(days.clamp(1, 366)) - 1))
                    .unwrap_or(today);
                Ok(Reply::Stats {
                    days: crate::stats::Stats::new(&self.store.dir)
                        .range(from, today)
                        .into_iter()
                        .map(|(d, secs)| stillwater_proto::DayStats {
                            date: d.to_string(),
                            secs,
                        })
                        .collect(),
                })
            }
            Request::ClearStats => {
                crate::stats::Stats::new(&self.store.dir).clear();
                info!("usage statistics deleted");
                Ok(Reply::Done)
            }
            Request::Lists => Ok(Reply::Lists {
                lists: self.lists.info(&self.state.settings),
            }),
            Request::RefreshLists => {
                if self.lists.dir().is_none() {
                    return Err(bad("list downloads are off in this daemon"));
                }
                self.lists.refresh_all();
                Ok(Reply::Done)
            }
        }
    }

    fn view(&self, item: &BlockItem, eval: &Evaluation, now: Timestamp) -> ItemView {
        use stillwater_core::ItemStatus as S;
        let usage = &self.runtime.usage;
        let z = self.zoned(now);
        let mut shown = item.clone();
        hide_phc(&mut shown.lock);
        let status = eval.status.get(&item.id).cloned().unwrap_or(S::Disabled);
        // In force (not paused, elsewhere or off) with an allowance that
        // applies at this moment: when that stretch ends.
        let interval_ends = (item.allowance != stillwater_core::Allowance::None
            && matches!(
                status,
                S::Allowed { .. } | S::Unlimited | S::Gated { .. } | S::Blocking { .. }
            ))
        .then(|| {
            item.schedule
                .allowed_stretch_end(item.allowance_during.as_ref(), &z)
        })
        .flatten()
        .map(|t| item.ends_at.map_or(t, |e| e.min(t)));
        ItemView {
            item: shown,
            status,
            locked: item.is_locked(now, &self.tz),
            used_secs: usage.used(item.id, &item.allowance, &z),
            session: usage
                .sessions
                .get(&item.id)
                .filter(|s| s.until > now)
                .cloned(),
            cycle: match &item.schedule {
                stillwater_core::Schedule::Cycle(c) if item.enabled && !item.is_finished(now) => {
                    c.phase_at(now).map(|p| {
                        use stillwater_core::schedule::CyclePhase as P;
                        let (round, phase, left_secs) = match p {
                            P::Work { round, left } => (round, "work", left),
                            P::Break { round, left } => (round, "break", left),
                            P::Waiting { round } => (round, "waiting", 0),
                        };
                        stillwater_proto::CycleView {
                            round,
                            rounds: c.rounds,
                            phase: phase.into(),
                            left_secs,
                        }
                    })
                }
                _ => None,
            },
            places: self.item_places_view(item, now),
            reentry: usage.reentry_info(item, &z),
            in_use: self.last_used.get(&item.id).is_some_and(|t| {
                *t <= now && now.duration_since(*t).as_secs() <= stillwater_proto::IN_USE_SECS
            }),
            interval_ends,
            sessions_left: item.prompt.as_ref().filter(|p| p.per_day > 0).map(|p| {
                p.per_day
                    .saturating_sub(usage.sessions_started(item.id, z.date()))
            }),
        }
    }

    /// Start (or keep) a gentle prompt's wait. Returns seconds still to wait.
    fn open_prompt(&mut self, id: ItemId, now: Timestamp) -> u64 {
        let Some(wait) = self
            .state
            .item(id)
            .and_then(|i| i.prompt.as_ref())
            .map(|p| i64::from(p.wait_secs))
        else {
            return 0;
        };
        // The wait only runs while the prompt is what stands in the way
        // (not during a visit, a re-entry wait or outside the rule's
        // times), so it can't be served in advance.
        let gated = matches!(
            self.evaluation(now).status.get(&id),
            Some(stillwater_core::ItemStatus::Gated { .. })
        );
        if !gated {
            return u64::try_from(wait).unwrap_or(0);
        }
        // A wait that ended more than half an hour ago without being used,
        // or that began before the last visit ended, starts over; a wait
        // still running is kept (leave and come back).
        let last_end = self.runtime.usage.last_session_end.get(&id).copied();
        let opened = &mut self.runtime.usage.prompt_opened;
        let stale = |t: &Timestamp| {
            now.duration_since(*t).as_secs() > wait + PROMPT_GRACE_SECS
                || last_end.is_some_and(|e| *t < e)
        };
        if opened.get(&id).is_none_or(stale) {
            opened.insert(id, now);
            self.save_runtime(now);
        }
        let since = self
            .runtime
            .usage
            .prompt_opened
            .get(&id)
            .map_or(0, |t| now.duration_since(*t).as_secs());
        u64::try_from(wait - since).unwrap_or(0)
    }

    fn start_session(&mut self, id: ItemId, minutes: u32, intent: &str, now: Timestamp) -> Res {
        let item = self.state.item(id).ok_or_else(|| not_found(id))?;
        let prompt = item
            .prompt
            .clone()
            .ok_or_else(|| bad("this rule has no gentle prompt"))?;
        let eval = self.evaluation(now);
        match eval.status.get(&id) {
            Some(stillwater_core::ItemStatus::Gated { .. }) => {}
            Some(stillwater_core::ItemStatus::Allowed { .. }) => {
                return Err(bad("a session is already open"));
            }
            _ => return Err(bad("this rule is not letting anyone in right now")),
        }
        let max = stillwater_core::item::MAX_INTENT_CHARS as usize;
        let min = (self.state.settings.min_intent_chars as usize).min(max);
        let intent: String = intent.trim().chars().take(max).collect();
        if prompt.ask_intent && intent.chars().count() < min.max(1) {
            return Err(bad(format!(
                "say what you are here to do in at least {min} characters"
            )));
        }
        if minutes == 0 || minutes > prompt.max_minutes {
            return Err(bad(format!("choose 1 to {} minutes", prompt.max_minutes)));
        }
        // A wait counts only if it began after the last visit ended and
        // hasn't gone stale.
        let last_end = self.runtime.usage.last_session_end.get(&id).copied();
        let grace = i64::from(prompt.wait_secs) + PROMPT_GRACE_SECS;
        let waited = self
            .runtime
            .usage
            .prompt_opened
            .get(&id)
            .filter(|t| last_end.is_none_or(|e| **t >= e))
            .map(|t| now.duration_since(*t).as_secs())
            .filter(|w| *w <= grace);
        // One second of slack for clock ticks between page and daemon.
        if waited.is_none_or(|w| w + 1 < i64::from(prompt.wait_secs)) {
            let left = self.open_prompt(id, now);
            return Err(bad(format!("wait {left} more seconds")));
        }
        let until = now
            .checked_add(SignedDuration::from_mins(i64::from(minutes)))
            .map_err(internal)?;
        let today = self.zoned(now).date();
        self.runtime.usage.start_session(
            id,
            stillwater_core::allowance::Session {
                started: now,
                until,
                intent: intent.clone(),
            },
            today,
        );
        self.save_runtime(now);
        info!(item = %id, minutes, %intent, "prompt session started");
        Ok(Reply::Done)
    }

    fn export(
        &self,
        now: Timestamp,
        password: Option<&str>,
    ) -> Result<Backup, (ErrorCode, String)> {
        let strip = |l: &mut Option<Lock>| {
            if let Some(l) = l {
                l.state = stillwater_core::lock::LockState::default();
            }
        };
        // Lock passwords travel as their Argon2 hash (never the password),
        // so restoring keeps the lock as it was.
        let mut settings = self.state.settings.clone();
        strip(&mut settings.protection_lock);
        let mut items: Vec<BlockItem> = self
            .state
            .items
            .iter()
            .filter(|i| !i.is_finished(now) || i.recurs(now))
            .cloned()
            .map(|mut i| {
                between_runs(&mut i, now);
                strip(&mut i.lock);
                i.paused_until = None;
                i.pause_from = None;
                i.created_at = None;
                i
            })
            .collect();
        let networks = self.export_networks(password, &mut items)?;
        Ok(Backup {
            format: BACKUP_FORMAT.into(),
            version: BACKUP_VERSION,
            exported_at: now,
            settings,
            items,
            networks,
        })
    }

    fn import(&mut self, backup: Backup, replace: bool, now: Timestamp) -> Res {
        if backup.format != BACKUP_FORMAT || backup.version > BACKUP_VERSION {
            return Err(bad("not a Stillwater backup this version can read"));
        }
        let mut skipped = Vec::new();
        if replace {
            let ids: Vec<ItemId> = self.state.items.iter().map(|i| i.id).collect();
            for id in ids {
                if let Err((_, why)) = self.delete_item(id, now) {
                    skipped.push(format!("kept existing rule {id}: {why}"));
                }
            }
        }
        let mut created = Vec::new();
        for mut item in backup.items {
            if item.is_finished(now) && !item.recurs(now) {
                skipped.push(format!("{}: already ended", item.name));
                continue;
            }
            between_runs(&mut item, now);
            // A lock-until in the past would be open anyway.
            drop_past_until(&mut item.lock, now);
            // Older backups may carry a prompt cooldown.
            item.fold_prompt_cooldown();
            let name = item.name.clone();
            match self.create_item(item, now) {
                Ok(Reply::Created { id }) => created.push(id),
                Ok(_) => {}
                Err((_, why)) => skipped.push(format!("{name}: {why}")),
            }
        }
        let mut settings = backup.settings;
        // Keep the current settings lock unless there is none yet.
        if self.state.settings.protection_lock.is_some() || settings.protection_lock.is_none() {
            settings
                .protection_lock
                .clone_from(&self.state.settings.protection_lock);
        } else {
            drop_past_until(&mut settings.protection_lock, now);
        }
        if settings.friend_is_master && !self.friend.is_set() {
            settings.friend_is_master = false;
            skipped.push("friend password as master key: no friend password is set here".into());
        }
        let settings_applied = match self.update_settings(settings, now) {
            Ok(_) => true,
            Err((_, why)) => {
                skipped.push(format!("settings: {why}"));
                false
            }
        };
        info!(
            created = created.len(),
            skipped = skipped.len(),
            "backup imported"
        );
        Ok(Reply::Imported {
            created,
            skipped,
            settings_applied,
        })
    }

    fn status(&self, now: Timestamp) -> StatusView {
        let eval = self.evaluation(now);
        StatusView {
            now,
            items: self
                .state
                .items
                .iter()
                .map(|i| self.view(i, &eval, now))
                .collect(),
            web_apps: self.web_apps_seen.iter().cloned().collect(),
            break_asks: self
                .break_asks
                .iter()
                .filter(|(_, t)| now.duration_since(**t) < SignedDuration::from_secs(30))
                .map(|(i, t)| (*i, *t))
                .collect(),
            app_prompts: self
                .held
                .iter()
                .map(|(id, h)| stillwater_proto::AppPromptView {
                    item: *id,
                    app: h.app.clone(),
                    since: h.since,
                    pids: h.pids.keys().copied().collect(),
                    closed: h.closed,
                    terminal: h.terminal,
                })
                .collect(),
            hosts_entries: self.hosts_entries,
            friend_password_set: self.friend.is_set(),
            version: env!("CARGO_PKG_VERSION").into(),
            watcher_connected: self.watch.connected,
            extensions: self.watch.extensions.clone(),
            vision_key_set: self
                .backends
                .sysconf
                .as_ref()
                .is_some_and(crate::sysconfig::SystemConfig::vision_key_set),
            nuclear_until: self
                .backends
                .sysconf
                .as_ref()
                .and_then(|s| crate::nuclear::until(&s.files, now)),
            nuclear_trial_done: self
                .backends
                .sysconf
                .as_ref()
                .is_some_and(|s| crate::nuclear::trial_done(&s.files)),
            device: self
                .runtime
                .device
                .as_ref()
                .filter(|d| d.active(now))
                .map(|d| stillwater_proto::DeviceView {
                    action: d.action,
                    until: d.until,
                }),
            device_trial_done: self.runtime.device_trial_done,
            network: self.network_status(),
        }
    }

    fn start_device(
        &mut self,
        action: crate::device::DeviceAction,
        minutes: u32,
        now: Timestamp,
    ) -> Res {
        use crate::device as dv;
        if self.backends.sysconf.is_none() {
            return Err(bad("not available in this mode"));
        }
        let trial = !self.runtime.device_trial_done;
        if !trial && !self.friend.is_set() {
            return Err(bad(
                "set a friend password first: it is the only way to end a device block early",
            ));
        }
        let current = self.runtime.device.clone().filter(|d| d.active(now));
        if trial && current.is_some() {
            return Err(bad("the device-block trial is running; wait for it to end"));
        }
        let end = crate::nuclear::end_time(now, dv::effective_minutes(minutes, !trial));
        let block = match current {
            Some(c) => {
                if c.action != action {
                    return Err((
                        ErrorCode::Locked,
                        "a different device block is running; it can't be changed".into(),
                    ));
                }
                if end <= c.until {
                    return Err((
                        ErrorCode::Locked,
                        "a device block can only be extended, not shortened".into(),
                    ));
                }
                dv::DeviceBlock { until: end, ..c }
            }
            None => dv::DeviceBlock {
                action,
                started: now,
                until: end,
            },
        };
        if action == dv::DeviceAction::Shutdown && self.poweroff_at.is_none() {
            self.poweroff_at = now
                .checked_add(SignedDuration::from_secs(dv::SHUTDOWN_NOTICE_SECS))
                .ok();
        }
        info!(?action, until = %block.until, trial, "device block started");
        self.runtime.device = Some(block);
        self.save_runtime(now);
        Ok(Reply::Device { until: end, trial })
    }

    /// Keep a device block in force; called every tick.
    fn enforce_device(&mut self, now: Timestamp) {
        use crate::device as dv;
        let Some(block) = self.runtime.device.clone() else {
            return;
        };
        if !block.active(now) {
            info!("device block over");
            self.runtime.device = None;
            self.poweroff_at = None;
            if !self.runtime.device_trial_done {
                self.runtime.device_trial_done = true;
            }
            self.save_runtime(now);
            self.backends.notifier.notify(
                "Device block over",
                "You can use the computer again.",
                false,
            );
            return;
        }
        let Some(sc) = self.backends.sysconf.as_mut() else {
            return;
        };
        match block.action {
            dv::DeviceAction::Shutdown => {
                let at = *self.poweroff_at.get_or_insert_with(|| {
                    // Daemon (re)started during the block: after a boot.
                    now.checked_add(SignedDuration::from_secs(dv::SHUTDOWN_BOOT_GRACE_SECS))
                        .unwrap_or(now)
                });
                if self.sysconf_ticks % 30 == 0 && at > now {
                    let secs = (at - now).get_seconds();
                    let until = block
                        .until
                        .to_zoned(self.tz.clone())
                        .strftime(self.state.settings.time_pattern())
                        .to_string();
                    self.backends.notifier.notify_replacing(
                        DEVICE_NOTE,
                        "The computer shuts down soon",
                        &format!(
                            "A device block is in force until {until}. Shutting down in {secs} s."
                        ),
                        true,
                    );
                }
                if now >= at {
                    warn!("device block: powering off");
                    if let Err(e) = sc.runner.run("systemctl", &["poweroff"], None) {
                        warn!(error = %e, "poweroff failed");
                    }
                    // Try again in a minute if it did not happen.
                    self.poweroff_at = now.checked_add(SignedDuration::from_secs(60)).ok();
                }
            }
            action => {
                if self.sysconf_ticks % 3 != 0 {
                    return;
                }
                let ids = sc
                    .runner
                    .run("loginctl", &["list-sessions", "-o", "json"], None)
                    .map(|j| dv::parse_sessions(&j))
                    .unwrap_or_default();
                let sessions: Vec<dv::Session> = ids
                    .into_iter()
                    .filter(|(_, uid)| *uid == self.owner_uid)
                    .filter_map(|(id, uid)| {
                        let kind = sc
                            .runner
                            .run(
                                "loginctl",
                                &["show-session", &id, "-p", "Type", "--value"],
                                None,
                            )
                            .ok()?;
                        Some(dv::Session {
                            id,
                            uid,
                            kind: kind.trim().to_owned(),
                        })
                    })
                    .collect();
                for args in dv::session_commands(action, self.owner_uid, &sessions) {
                    let a: Vec<&str> = args.iter().map(String::as_str).collect();
                    if let Err(e) = sc.runner.run("loginctl", &a, None) {
                        warn!(error = %e, ?a, "device block: loginctl failed");
                    }
                }
            }
        }
    }

    fn nuclear(&mut self, minutes: u32, harden_boot: bool, now: Timestamp) -> Res {
        use crate::nuclear as n;
        let owner = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(self.owner_uid))
            .ok()
            .flatten()
            .ok_or_else(|| internal("owner account not found"))?;
        let sc = self
            .backends
            .sysconf
            .as_mut()
            .ok_or_else(|| bad("not available in this mode"))?;
        let trial = !n::trial_done(&sc.files);
        if trial && n::until(&sc.files, now).is_some() {
            return Err(bad("the nuclear trial is running; wait for it to end"));
        }
        let end = n::end_time(now, n::effective_minutes(minutes, !trial));
        if let Some(current) = n::until(&sc.files, now)
            && end <= current
        {
            return Err((
                ErrorCode::Locked,
                "nuclear mode can only be extended, not shortened".into(),
            ));
        }
        n::preflight(&sc.files, sc.runner.as_mut()).map_err(bad)?;
        n::install_pam(&sc.files, &owner.name).map_err(internal)?;
        if harden_boot {
            n::harden_boot(&sc.files, sc.runner.as_mut()).map_err(internal)?;
        }
        n::set_until(&sc.files, Some(end)).map_err(internal)?;
        let _ = n::set_clock_style(&sc.files, self.state.settings.clock_24h);
        if trial {
            n::mark_trial(&sc.files, true).map_err(internal)?;
        }
        // Forget cached sudo passwords and close root shells already open
        // in the owner's session.
        let ts = sc.files.path("run/sudo/ts");
        for e in std::fs::read_dir(ts).into_iter().flatten().flatten() {
            let _ = std::fs::remove_file(e.path());
        }
        let roots: Vec<i32> = self
            .backends
            .procs
            .list()
            .into_iter()
            // Only shells and sudo/su themselves: killing package managers
            // mid-upgrade could break the system.
            .filter(|p| {
                p.uid == 0
                    && p.pid > 1
                    && ROOT_SHELLS.contains(&p.comm.as_str())
                    && self.backends.procs.loginuid(p.pid) == Some(self.owner_uid)
            })
            .map(|p| p.pid)
            .collect();
        for pid in &roots {
            self.backends.procs.signal(*pid, Signal::SIGKILL);
        }
        warn!(until = %end, trial, closed_root_processes = roots.len(), "nuclear mode on");
        self.backends.notifier.notify(
            "Nuclear mode is on",
            &format!(
                "No admin rights (sudo, su, password prompts) until {}.",
                end.to_zoned(self.tz.clone())
                    .strftime(self.state.settings.time_pattern())
            ),
            true,
        );
        Ok(Reply::Nuclear { until: end, trial })
    }

    /// Password locks: hash a new password; never keep it in the clear.
    fn prepare_password(kind: &mut LockKind) -> Result<(), (ErrorCode, String)> {
        if let LockKind::Password { phc, new_password } = kind {
            if let Some(pw) = new_password.take() {
                if pw.chars().count() < stillwater_core::lock::MIN_LOCK_PASSWORD_CHARS {
                    return Err(bad(format!(
                        "a lock password needs at least {} characters",
                        stillwater_core::lock::MIN_LOCK_PASSWORD_CHARS
                    )));
                }
                *phc =
                    crate::secrets::FriendSecret::hash(&pw).map_err(|e| internal(e.to_string()))?;
            } else if phc.is_empty() || phc == HIDDEN_PHC {
                return Err(bad("a password lock needs a password"));
            } else if !crate::secrets::FriendSecret::is_our_hash(phc) {
                // Only a hash this daemon made (from a backup): a costlier
                // one would stall the daemon each time it is checked.
                return Err(bad(
                    "this lock's password hash isn't one Stillwater makes; set the password again",
                ));
            }
        }
        Ok(())
    }

    /// A new or changed lock: hash a password kind, check the kinds, and
    /// start from a fresh (closed) state.
    fn fresh_lock(l: &mut Lock) -> Result<(), (ErrorCode, String)> {
        for k in &mut l.kinds {
            Self::prepare_password(k)?;
        }
        let mut fresh = Lock::with_kinds(l.kinds.clone()).map_err(|e| bad(e.to_string()))?;
        fresh.hold_while_active = l.hold_while_active;
        *l = fresh;
        Ok(())
    }

    fn check_new_lock(item: &mut BlockItem, now: Timestamp) -> Result<(), (ErrorCode, String)> {
        if let Some(l) = &mut item.lock {
            Self::fresh_lock(l)?;
            if l.until_at().is_some_and(|at| at <= now) {
                return Err(bad("a lock-until time must be in the future"));
            }
        }
        Ok(())
    }

    /// Calendar dates before this one no longer matter in a schedule
    /// (yesterday still does: its overnight ranges reach into today).
    fn dates_kept_from(&self, now: Timestamp) -> jiff::civil::Date {
        let today = self.zoned(now).date();
        today.yesterday().unwrap_or(today)
    }

    fn create_item(&mut self, mut item: BlockItem, now: Timestamp) -> Res {
        item.prune_dates_before(self.dates_kept_from(now));
        // An older client may still send a prompt cooldown.
        item.fold_prompt_cooldown();
        if let Some(r) = &mut item.reenable {
            r.normalize();
        }
        item.validate().map_err(|e| bad(e.to_string()))?;
        self.check_places(&mut item)?;
        if item.ends_at.is_some_and(|e| e <= now) {
            return Err(bad("the end time is in the past"));
        }
        Self::check_new_lock(&mut item, now)?;
        self.check_presets(&item)?;
        item.paused_until = None;
        item.pause_from = None;
        item.created_at = Some(now);
        item.id = self.state.alloc_id();
        let id = item.id;
        info!(%id, name = %item.name, "item created");
        self.state.items.push(item);
        self.persist()?;
        Ok(Reply::Created { id })
    }

    fn check_presets(&self, item: &BlockItem) -> Result<(), (ErrorCode, String)> {
        if let Some(p) = item.web.presets.iter().find(|p| {
            !self.presets.contains_key(*p)
                && !crate::lists::sources(&self.state.settings)
                    .iter()
                    .any(|s| &s.preset == *p)
        }) {
            let known: Vec<_> = self.presets.keys().cloned().collect();
            return Err(bad(format!(
                "unknown preset {p:?}; available: {}",
                known.join(", ")
            )));
        }
        Ok(())
    }

    fn update_item(&mut self, mut new: BlockItem, now: Timestamp) -> Res {
        new.prune_dates_before(self.dates_kept_from(now));
        // An older client may still send a prompt cooldown: it becomes
        // (part of) the re-entry wait, never a loosening nor a way to
        // loosen.
        new.fold_prompt_cooldown();
        if let Some(r) = &mut new.reenable {
            r.normalize();
        }
        new.validate().map_err(|e| bad(e.to_string()))?;
        self.check_places(&mut new)?;
        self.check_presets(&new)?;
        let old = self
            .state
            .item(new.id)
            .ok_or_else(|| not_found(new.id))?
            .clone();
        new.created_at = old.created_at;
        restore_phc(&mut new.lock, old.lock.as_ref());
        // A lock-until that has passed holds nothing back: drop it from
        // both sides (a client re-sending it must not be refused, and
        // leaving it out is not a loosening).
        drop_past_until(&mut new.lock, now);
        let mut old_cmp = old.clone();
        drop_past_until(&mut old_cmp.lock, now);
        // Compare like with like (stored items are folded already).
        old_cmp.fold_prompt_cooldown();
        // Lock state is daemon-owned: carry it over when the lock is unchanged.
        match (&old_cmp.lock, &mut new.lock) {
            (Some(o), Some(n)) if Lock::same_kinds(o, n) => n.state = o.state.clone(),
            (_, Some(_)) => Self::check_new_lock(&mut new, now)?,
            _ => {}
        }
        let change = classify_item_update(&old_cmp, &new, now, &self.tz);
        if change == Change::Loosen && old.is_locked(now, &self.tz) {
            return Err(locked(&format!("rule {} ({})", old.id, old.name)));
        }
        info!(id = %old.id, ?change, "item updated");
        // Turning back on counts from the moment it was switched off.
        if new.enabled {
            self.runtime.switched_off.remove(&new.id);
        } else if old.enabled {
            self.runtime.switched_off.insert(new.id, now);
        }
        if let Some(slot) = self.state.item_mut(new.id) {
            *slot = new;
        }
        self.persist()?;
        self.save_runtime(now);
        Ok(Reply::Done)
    }

    fn delete_item(&mut self, id: ItemId, now: Timestamp) -> Res {
        let item = self.state.item(id).ok_or_else(|| not_found(id))?;
        // A locked item is guarded whether it is on, off or between runs.
        if item.is_locked(now, &self.tz) {
            return Err(locked(&format!("rule {id} ({})", item.name)));
        }
        self.state.items.retain(|i| i.id != id);
        self.runtime.usage.retain(|i| i != id);
        self.runtime.switched_off.remove(&id);
        self.pending_codes.remove(&LockTarget::Item(id));
        info!(%id, "item deleted");
        self.persist()?;
        Ok(Reply::Done)
    }

    /// Breaks left today for an item with a break rule.
    fn breaks_left(
        &self,
        id: ItemId,
        now: Timestamp,
    ) -> Result<(stillwater_core::item::BreakRule, u32), (ErrorCode, String)> {
        let item = self.state.item(id).ok_or_else(|| not_found(id))?;
        let rule = item.breaks.ok_or_else(|| bad("this rule has no breaks"))?;
        let today = self.zoned(now).date();
        let taken = match self.runtime.breaks.get(&id) {
            Some((d, n)) if *d == today => *n,
            _ => 0,
        };
        let earned = if rule.earn_every > 0 {
            let secs = match self.runtime.in_force.get(&id) {
                Some((d, s)) if *d == today => *s,
                _ => 0,
            };
            u32::try_from(secs / (u64::from(rule.earn_every) * 60)).unwrap_or(u32::MAX)
        } else {
            0
        };
        let allowed = rule
            .per_day
            .saturating_add(earned)
            .min(stillwater_core::item::MAX_BREAKS_PER_DAY);
        let left = allowed.saturating_sub(taken);
        if left == 0 {
            return Err(bad(if rule.earn_every > 0 {
                format!(
                    "no breaks left right now; one more is earned for every {} minutes the rule is in force",
                    rule.earn_every
                )
            } else {
                format!("no breaks left today ({} a day)", rule.per_day)
            }));
        }
        Ok((rule, left))
    }

    /// Earned breaks: count the seconds each such item is in force today.
    fn count_in_force(&mut self, eval: &Evaluation, now: Timestamp) {
        let step = self
            .last_counted
            .map_or(0, |t| now.duration_since(t).as_secs().clamp(0, 5));
        self.last_counted = Some(now);
        if step == 0 {
            return;
        }
        let today = self.zoned(now).date();
        for item in &self.state.items {
            if item.breaks.is_none_or(|b| b.earn_every == 0)
                || !eval
                    .status
                    .get(&item.id)
                    .is_some_and(stillwater_core::ItemStatus::is_blocking)
            {
                continue;
            }
            let e = self.runtime.in_force.entry(item.id).or_insert((today, 0));
            if e.0 != today {
                *e = (today, 0);
            }
            e.1 = e.1.saturating_add(step.unsigned_abs());
        }
    }

    fn request_break(&mut self, id: ItemId, now: Timestamp) -> Res {
        let (rule, left) = self.breaks_left(id, now)?;
        let mut rng = rand::rng();
        let code: String = (0..rule.code_chars)
            .map(|_| char::from(CODE_CHARSET[rng.random_range(0..CODE_CHARSET.len())]))
            .collect();
        let expires = now
            .checked_add(SignedDuration::from_secs(CODE_TTL_SECS))
            .unwrap_or(now);
        self.break_codes.insert(
            id,
            PendingCode {
                code: code.clone(),
                expires,
            },
        );
        Ok(Reply::BreakCode {
            code,
            left_today: left,
        })
    }

    fn take_break(&mut self, id: ItemId, typed: &str, now: Timestamp) -> Res {
        let (rule, _) = self.breaks_left(id, now)?;
        if rule.code_chars > 0 {
            let ok = self
                .break_codes
                .get(&id)
                .is_some_and(|p| p.expires > now && p.code == typed);
            if !ok {
                return Err(bad(
                    "that is not the code (ask for a new one if it expired)",
                ));
            }
        }
        self.break_codes.remove(&id);
        self.break_asks.remove(&id);
        let today = self.zoned(now).date();
        let item = self.state.item_mut(id).ok_or_else(|| not_found(id))?;
        item.paused_until = now
            .checked_add(SignedDuration::from_mins(i64::from(rule.minutes)))
            .ok();
        item.pause_from = None;
        info!(%id, minutes = rule.minutes, "break taken");
        self.persist()?;
        let e = self.runtime.breaks.entry(id).or_insert((today, 0));
        if e.0 != today {
            *e = (today, 0);
        }
        e.1 += 1;
        self.save_runtime(now);
        Ok(Reply::Done)
    }

    fn pause(&mut self, id: ItemId, minutes: u32, now: Timestamp) -> Res {
        if minutes == 0 || minutes > MAX_PAUSE_MINUTES {
            return Err(bad(format!("pause must be 1–{MAX_PAUSE_MINUTES} minutes")));
        }
        let limit = self.state.settings.pause_limit_per_day;
        let delay = i64::from(self.state.settings.pause_delay_secs);
        let today = self.zoned(now).date();
        let taken = if self.runtime.pause_day == Some(today) {
            self.runtime.pauses
        } else {
            0
        };
        let item = self.state.item_mut(id).ok_or_else(|| not_found(id))?;
        if item.is_locked(now, &self.tz) {
            return Err(locked(&format!("rule {id} ({})", item.name)));
        }
        if limit > 0 && taken >= limit {
            return Err(bad(format!(
                "no pauses left today (the limit is {limit} a day)"
            )));
        }
        let from = now
            .checked_add(SignedDuration::from_secs(delay))
            .unwrap_or(now);
        item.paused_until = from
            .checked_add(SignedDuration::from_mins(i64::from(minutes)))
            .ok();
        item.pause_from = (delay > 0).then_some(from);
        info!(%id, minutes, delay, "item paused");
        self.persist()?;
        self.runtime.pause_day = Some(today);
        self.runtime.pauses = taken + 1;
        self.save_runtime(now);
        Ok(Reply::Done)
    }

    /// Turn items on whose autostart time has come (or whose sign-in rule
    /// sees a new sign-in).
    fn autostart(&mut self, now: Timestamp) {
        let zoned = self.zoned(now);
        let signin = self.watch.display.as_ref().and_then(|d| {
            let m = std::fs::metadata(&d.xauthority).ok()?.modified().ok()?;
            let secs = m.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
            Some(format!("{}@{secs}", d.xauthority.display()))
        });
        let new_signin = signin.is_some() && signin != self.runtime.signin_key;
        // The daemon is frozen while the computer sleeps: a gap of more
        // than half a minute between ticks is a wake-up.
        let woke = self
            .last_tick
            .is_some_and(|t| now.duration_since(t) > SignedDuration::from_secs(30));
        self.last_tick = Some(now);
        if woke {
            info!("woke from sleep");
        }
        let mut fire: Vec<(ItemId, Timestamp, &'static str)> = Vec::new();
        for item in &self.state.items {
            let last = self.runtime.autostarted.get(&item.id).copied();
            for a in &item.autostart {
                let due = match a {
                    stillwater_core::item::Autostart::SignIn { minutes } => new_signin
                        .then(|| {
                            now.checked_add(SignedDuration::from_mins(i64::from(*minutes)))
                                .ok()
                        })
                        .flatten()
                        .map(|end| (end, "at sign-in")),
                    stillwater_core::item::Autostart::Wake { minutes } => woke
                        .then(|| {
                            now.checked_add(SignedDuration::from_mins(i64::from(*minutes)))
                                .ok()
                        })
                        .flatten()
                        .map(|end| (end, "after sleep")),
                    other => other.due(&zoned, last).map(|(_, end)| (end, "on schedule")),
                };
                if let Some((end, why)) = due {
                    fire.push((item.id, end, why));
                    break;
                }
            }
        }
        if new_signin {
            self.runtime.signin_key = signin;
        }
        if fire.is_empty() {
            if new_signin {
                self.save_runtime(now);
            }
            return;
        }
        let tz = self.tz.clone();
        let mut notes = Vec::new();
        for (id, end, why) in fire {
            self.runtime.autostarted.insert(id, now);
            let Some(item) = self.state.item_mut(id) else {
                continue;
            };
            let running = item.enabled && !item.is_finished(now);
            if running && item.ends_at.is_none() {
                continue; // already on for good
            }
            let end = if running {
                item.ends_at.map_or(end, |e| e.max(end))
            } else {
                end
            };
            item.enabled = true;
            item.ends_at = Some(end);
            if !running {
                item.created_at = Some(now);
                item.paused_until = None;
                item.pause_from = None;
            }
            info!(%id, %end, why, "autostart");
            let until = end.to_zoned(tz.clone()).strftime("%H:%M").to_string();
            notes.push(format!("“{}” is on until {until} ({why}).", item.name));
        }
        if let Err(e) = self.persist() {
            warn!(error = ?e, "could not save autostart");
        }
        self.save_runtime(now);
        if !notes.is_empty() {
            self.backends
                .notifier
                .notify("Block started", &notes.join("\n"), false);
        }
    }

    /// Turn switched-off items back on when one of their set times has
    /// come since they were switched off (also a time missed while the
    /// computer was off or asleep).
    fn reenable(&mut self, now: Timestamp) {
        let off: BTreeSet<ItemId> = self
            .state
            .items
            .iter()
            .filter(|i| !i.enabled && i.reenable.is_some())
            .map(|i| i.id)
            .collect();
        let before = self.runtime.switched_off.len();
        self.runtime.switched_off.retain(|id, _| off.contains(id));
        let mut changed = self.runtime.switched_off.len() != before;
        let mut fire = Vec::new();
        for item in &self.state.items {
            let Some(r) = item.reenable.as_ref().filter(|_| !item.enabled) else {
                continue;
            };
            let since = *self.runtime.switched_off.entry(item.id).or_insert_with(|| {
                changed = true;
                now
            });
            if item.is_finished(now) {
                continue;
            }
            if r.next_after(since, &self.tz).is_some_and(|at| at <= now) {
                fire.push(item.id);
            }
        }
        let mut names = Vec::new();
        for id in fire {
            if let Some(item) = self.state.item_mut(id) {
                item.enabled = true;
                info!(%id, name = %item.name, "switched-off rule turned back on");
                names.push(item.name.clone());
            }
            self.runtime.switched_off.remove(&id);
            changed = true;
        }
        if !names.is_empty() {
            if let Err(e) = self.persist() {
                warn!(error = ?e, "could not save a rule turned back on");
            }
            for name in names {
                self.backends.notifier.notify(
                    "Rule turned back on",
                    &format!("“{name}” was turned back on."),
                    false,
                );
            }
        }
        if changed {
            self.save_runtime(now);
        }
    }

    /// Re-entry waits: record entries that ended by themselves.
    fn settle_reentry(&mut self, now: Timestamp) {
        let mut changed = false;
        for item in &self.state.items {
            changed |= self.runtime.usage.settle_reentry(item, now);
        }
        if changed {
            self.save_runtime(now);
        }
    }

    /// A Pomodoro waiting for Start must not end (or unlock) meanwhile:
    /// keep its end, and an until-the-end lock, a few minutes past where
    /// they would be if the round started now.
    fn extend_waiting_cycles(&mut self, now: Timestamp) {
        let mut changed = false;
        for item in &mut self.state.items {
            let stillwater_core::Schedule::Cycle(c) = &item.schedule else {
                continue;
            };
            if !item.enabled {
                continue;
            }
            let mut moved = *c;
            if !moved.start_round(now) {
                continue;
            }
            let Some(old) = item.ends_at else {
                continue;
            };
            let due = moved.end();
            if old > due.checked_add(SignedDuration::from_mins(1)).unwrap_or(due) {
                continue;
            }
            let new = due.checked_add(SignedDuration::from_mins(5)).unwrap_or(due);
            if let Some(l) = &mut item.lock
                && let Some(LockKind::Until { at }) = l.kind_mut(StepKind::Until)
                && *at == old
            {
                *at = new;
            }
            item.ends_at = Some(new);
            changed = true;
        }
        if changed && let Err(e) = self.persist() {
            warn!(error = ?e, "could not save a waiting Pomodoro");
        }
    }

    /// Restart locks learn the current boot, and open after a reboot.
    fn note_boot(&mut self) {
        let Some(boot) = self.boot_id.clone() else {
            return;
        };
        let mut changed = false;
        for i in &mut self.state.items {
            if let Some(l) = &mut i.lock {
                changed |= l.note_boot(&boot);
            }
        }
        if let Some(l) = &mut self.state.settings.protection_lock {
            changed |= l.note_boot(&boot);
        }
        if changed && let Err(e) = self.persist() {
            warn!(error = ?e, "could not save restart-lock state");
        }
    }

    /// What a target's lock needs, with the item's schedule in mind.
    fn needs_of(
        &self,
        target: LockTarget,
        now: Timestamp,
    ) -> Result<Option<LockNeeds>, (ErrorCode, String)> {
        match target {
            LockTarget::Item(id) => Ok(self
                .state
                .item(id)
                .ok_or_else(|| not_found(id))?
                .lock_needs(now, &self.tz)),
            LockTarget::Protection => Ok(self
                .state
                .settings
                .protection_lock
                .as_ref()
                .map(|l| l.needs(now))),
        }
    }

    fn lock_ref(&self, target: LockTarget) -> Result<Option<&Lock>, (ErrorCode, String)> {
        match target {
            LockTarget::Item(id) => Ok(self
                .state
                .item(id)
                .ok_or_else(|| not_found(id))?
                .lock
                .as_ref()),
            LockTarget::Protection => Ok(self.state.settings.protection_lock.as_ref()),
        }
    }

    fn lock_mut(&mut self, target: LockTarget) -> Result<Option<&mut Lock>, (ErrorCode, String)> {
        match target {
            LockTarget::Item(id) => Ok(self
                .state
                .item_mut(id)
                .ok_or_else(|| not_found(id))?
                .lock
                .as_mut()),
            LockTarget::Protection => Ok(self.state.settings.protection_lock.as_mut()),
        }
    }

    /// Whether the target's lock is held by its rule being in force (for
    /// never-while-in-force and outside-schedule steps). The settings lock
    /// has no schedule: an outside-schedule kind there never opens.
    fn lock_in_force(
        &self,
        target: LockTarget,
        now: Timestamp,
    ) -> Result<bool, (ErrorCode, String)> {
        match target {
            LockTarget::Item(id) => Ok(self
                .state
                .item(id)
                .ok_or_else(|| not_found(id))?
                .lock_in_force(now, &self.tz)),
            LockTarget::Protection => Ok(true),
        }
    }

    /// Issue a fresh code for a code lock (or a combined lock's code step).
    fn issue_code(
        &mut self,
        target: LockTarget,
        length: u16,
        now: Timestamp,
    ) -> (String, Timestamp) {
        let mut rng = rand::rng();
        let code: String = (0..length)
            .map(|_| char::from(CODE_CHARSET[rng.random_range(0..CODE_CHARSET.len())]))
            .collect();
        let expires = now
            .checked_add(SignedDuration::from_secs(CODE_TTL_SECS))
            .unwrap_or(now);
        self.pending_codes.insert(
            target,
            PendingCode {
                code: code.clone(),
                expires,
            },
        );
        (code, expires)
    }

    /// Every step of the target's lock and where it stands, with a code
    /// just issued (if any).
    fn steps_reply(
        &self,
        target: LockTarget,
        now: Timestamp,
        fresh_code: Option<(String, Timestamp)>,
    ) -> Res {
        let needs = self.needs_of(target, now)?;
        let Some(lock) = self.lock_ref(target)? else {
            return Ok(Reply::Unlock(UnlockInfo::Steps {
                open: true,
                open_until: None,
                held: false,
                steps: Vec::new(),
            }));
        };
        let (open, open_until) = match needs {
            Some(LockNeeds::Open { until }) => (true, until),
            None => (true, None),
            _ => (false, None),
        };
        let in_force = self.lock_in_force(target, now)?;
        let mut fresh_code = fresh_code;
        let steps = lock
            .steps(now, in_force)
            .into_iter()
            .map(|step| {
                let (code, expires) = if step.kind == StepKind::Code && !open {
                    fresh_code
                        .take()
                        .map_or((None, None), |(c, e)| (Some(c), Some(e)))
                } else {
                    (None, None)
                };
                UnlockStep {
                    step,
                    code,
                    expires,
                }
            })
            .collect();
        Ok(Reply::Unlock(UnlockInfo::Steps {
            open,
            open_until,
            held: matches!(needs, Some(LockNeeds::OutsideSchedule)),
            steps,
        }))
    }

    /// Start opening a lock. One-kind locks answer as they always have,
    /// unless the client asks for steps; combined locks always answer with
    /// their steps: a running cooldown starts, a fresh code is issued for
    /// a code step not yet done, and the lock opens if every step is done.
    fn request_unlock(&mut self, target: LockTarget, steps: bool, now: Timestamp) -> Res {
        let combined = self.lock_ref(target)?.is_some_and(Lock::is_combined);
        if !combined && !steps {
            return self.request_unlock_one(target, now);
        }
        // Open, no lock, or held while the rule is in force: nothing to do.
        if matches!(
            self.needs_of(target, now)?,
            None | Some(LockNeeds::Open { .. } | LockNeeds::OutsideSchedule)
        ) {
            return self.steps_reply(target, now, None);
        }
        let in_force = self.lock_in_force(target, now)?;
        let Some(lock) = self.lock_mut(target)? else {
            return self.steps_reply(target, now, None);
        };
        let cooldown_before = lock.state.cooldown_started;
        if lock.has(StepKind::Cooldown) {
            lock.start_cooldown(now).map_err(|e| bad(e.to_string()))?;
        }
        let started = lock.state.cooldown_started != cooldown_before;
        let opened = lock.try_open(now, in_force);
        let code_len = match lock.kind(StepKind::Code) {
            Some(LockKind::Code { length })
                if !opened
                    && !lock
                        .steps(now, in_force)
                        .iter()
                        .any(|s| s.kind == StepKind::Code && s.done) =>
            {
                Some(*length)
            }
            _ => None,
        };
        let fresh = code_len.map(|len| self.issue_code(target, len, now));
        if started {
            info!(?target, "cooldown started");
        }
        if opened {
            info!(?target, "lock opened: every step done");
        }
        self.persist()?;
        self.steps_reply(target, now, fresh)
    }

    /// `request_unlock` for a one-kind lock, unchanged for older clients.
    fn request_unlock_one(&mut self, target: LockTarget, now: Timestamp) -> Res {
        let Some(needs) = self.needs_of(target, now)? else {
            return Ok(Reply::Unlock(UnlockInfo::Needs {
                needs: LockNeeds::Open { until: None },
            }));
        };
        match needs {
            LockNeeds::Code { length } => {
                let (code, expires) = self.issue_code(target, length, now);
                Ok(Reply::Unlock(UnlockInfo::Code { code, expires }))
            }
            LockNeeds::StartCooldown { .. } => {
                if let Some(l) = self.lock_mut(target)? {
                    l.start_cooldown(now).map_err(|e| bad(e.to_string()))?;
                }
                self.persist()?;
                let needs = self
                    .lock_ref(target)?
                    .map_or(LockNeeds::Open { until: None }, |l| l.needs(now));
                info!(?target, "cooldown started");
                Ok(Reply::Unlock(UnlockInfo::Needs { needs }))
            }
            needs => Ok(Reply::Unlock(UnlockInfo::Needs { needs })),
        }
    }

    /// Check one proof against the lock; the step it satisfies.
    fn check_proof(
        &mut self,
        target: LockTarget,
        lock: &Lock,
        proof: &Proof,
        now: Timestamp,
    ) -> Result<StepKind, (ErrorCode, String)> {
        match proof {
            Proof::Code { code } => {
                if !lock.has(StepKind::Code) {
                    return Err(bad("this lock does not take a code"));
                }
                let pending = self
                    .pending_codes
                    .get(&target)
                    .ok_or_else(|| bad("request a code first"))?;
                if pending.expires <= now {
                    self.pending_codes.remove(&target);
                    return Err(bad("the code expired; request a new one"));
                }
                if !constant_time_eq(pending.code.as_bytes(), code.trim().as_bytes()) {
                    // A wrong answer burns the code, so it cannot be brute-forced.
                    self.pending_codes.remove(&target);
                    return Err((
                        ErrorCode::WrongProof,
                        "the code does not match; request a new one".into(),
                    ));
                }
                self.pending_codes.remove(&target);
                Ok(StepKind::Code)
            }
            Proof::Password { password } => {
                let Some(LockKind::Password { phc, .. }) = lock.kind(StepKind::Password) else {
                    return Err(bad("this lock does not take a password"));
                };
                if let Some(t) = self.password_wait.filter(|t| *t > now) {
                    return Err(bad(format!(
                        "wait {} s before trying again",
                        (t - now).get_seconds().max(1)
                    )));
                }
                if !crate::secrets::FriendSecret::matches(phc, password) {
                    self.password_failures = self.password_failures.saturating_add(1);
                    let secs = 5_i64 << self.password_failures.min(10).saturating_sub(1);
                    self.password_wait = now
                        .checked_add(SignedDuration::from_secs(secs.min(3600)))
                        .ok();
                    return Err((ErrorCode::WrongProof, "wrong password".into()));
                }
                self.password_failures = 0;
                self.password_wait = None;
                Ok(StepKind::Password)
            }
            Proof::Friend { password } => {
                if !lock.has(StepKind::Friend) {
                    return Err(bad("the friend password does not open this lock"));
                }
                self.friend
                    .verify(password, now)
                    .map_err(|e| from_secret(&e))?;
                Ok(StepKind::Friend)
            }
        }
    }

    /// Give proofs. Each one satisfies its step (for a short while on a
    /// combined lock); the lock opens once every step is done at the same
    /// moment. The friend password as a master key opens any lock on its
    /// own, combined or not.
    fn unlock(
        &mut self,
        target: LockTarget,
        proof: Option<Proof>,
        proofs: Option<Vec<Proof>>,
        now: Timestamp,
    ) -> Res {
        let lock = self
            .lock_ref(target)?
            .cloned()
            .ok_or_else(|| bad("there is no lock to open"))?;
        let want_steps = lock.is_combined() || proofs.is_some();
        let all: Vec<Proof> = proof
            .into_iter()
            .chain(proofs.into_iter().flatten())
            .collect();
        let answer = |d: &Self| {
            if want_steps {
                d.steps_reply(target, now, None)
            } else {
                Ok(Reply::Done)
            }
        };
        match self.needs_of(target, now)? {
            Some(LockNeeds::Open { .. }) | None => return answer(self),
            Some(LockNeeds::OutsideSchedule) => {
                return Err(locked("this rule while it is in force"));
            }
            _ => {}
        }
        if all.is_empty() && !want_steps {
            return Err(bad(
                "give a proof: a code, the friend password or the lock password",
            ));
        }
        let step_of = |p: &Proof| match p {
            Proof::Code { .. } => StepKind::Code,
            Proof::Friend { .. } => StepKind::Friend,
            Proof::Password { .. } => StepKind::Password,
        };
        let types: BTreeSet<StepKind> = all.iter().map(step_of).collect();
        if types.len() != all.len() {
            return Err(bad("give each kind of proof only once"));
        }
        // The master key opens every lock on its own.
        if self.state.settings.friend_is_master
            && let Some(Proof::Friend { password }) =
                all.iter().find(|p| matches!(p, Proof::Friend { .. }))
        {
            self.friend
                .verify(password, now)
                .map_err(|e| from_secret(&e))?;
            if let Some(l) = self.lock_mut(target)? {
                l.open_for_window(now);
            }
            info!(?target, "lock opened with the friend password (master key)");
            self.persist()?;
            return answer(self);
        }
        let in_force = self.lock_in_force(target, now)?;
        let mut given = Vec::new();
        let mut failed = None;
        for p in &all {
            match self.check_proof(target, &lock, p, now) {
                Ok(step) => given.push(step),
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        let mut opened = false;
        if let Some(l) = self.lock_mut(target)? {
            for step in &given {
                l.record(*step, now);
            }
            if failed.is_none() {
                opened = l.try_open(now, in_force);
            }
        }
        if !given.is_empty() || opened {
            // Proofs already accepted keep counting even if a later one failed.
            self.persist()?;
        }
        if let Some(e) = failed {
            return Err(e);
        }
        if opened {
            info!(?target, "lock opened");
        } else if !given.is_empty() {
            info!(?target, steps = ?given, "lock steps done");
        }
        answer(self)
    }

    fn update_settings(&mut self, mut new: Settings, now: Timestamp) -> Res {
        let old = self.state.settings.clone();
        restore_phc(&mut new.protection_lock, old.protection_lock.as_ref());
        match (&old.protection_lock, &mut new.protection_lock) {
            (Some(o), Some(n)) if Lock::same_kinds(o, n) => n.state = o.state.clone(),
            (_, Some(n)) => Self::fresh_lock(n)?,
            _ => {}
        }
        if new
            .protection_lock
            .as_ref()
            .is_some_and(|l| l.has(StepKind::OutsideSchedule))
        {
            return Err(bad("the settings lock has no schedule; pick another kind"));
        }
        let change = classify_settings_update(&old, &new);
        let protection_closed = old
            .protection_lock
            .as_ref()
            .is_some_and(|l| !l.is_open(now));
        if change == Change::Loosen && protection_closed {
            return Err(locked("the protection settings"));
        }
        // A list a locked block uses is part of that block: it can't be
        // removed, renamed or pointed elsewhere until the block's lock opens.
        let pinned = self.locked_presets(now);
        if let Some(l) = old
            .custom_lists
            .iter()
            .find(|l| pinned.contains_key(&l.preset()) && !new.custom_lists.contains(*l))
        {
            let by = pinned.get(&l.preset()).cloned().unwrap_or_default();
            return Err(locked(&format!("the list {:?} (used by {by})", l.name)));
        }
        // Tamper protection exists to guard the locks: it can't be switched
        // off while one of them is closed.
        if old.block_tamper_tools && !new.block_tamper_tools && self.anything_locked(now) {
            return Err(locked("tamper protection (a rule's lock is closed)"));
        }
        if new.friend_is_master && !self.friend.is_set() {
            return Err(bad("set a friend password first"));
        }
        // The friend password as a master key opens every lock: turning it
        // on while one is closed would be a way out of it.
        if new.friend_is_master && !old.friend_is_master && self.anything_locked(now) {
            return Err(locked(
                "the friend password as a master key (a rule's lock is closed)",
            ));
        }
        check_custom_lists(&new.custom_lists)?;
        if new.pause_delay_secs > stillwater_core::item::MAX_PAUSE_DELAY_SECS {
            return Err(bad("the pause delay can be at most 1 hour"));
        }
        if new.min_intent_chars > stillwater_core::item::MAX_INTENT_CHARS {
            return Err(bad(format!(
                "the shortest intent can be at most {} characters",
                stillwater_core::item::MAX_INTENT_CHARS
            )));
        }
        if new.custom_lists.len() > stillwater_core::item::MAX_CUSTOM_LISTS {
            return Err(bad(format!(
                "at most {} lists of your own",
                stillwater_core::item::MAX_CUSTOM_LISTS
            )));
        }
        if new.week_starts_on > 6 {
            return Err(bad("week_starts_on is a day: 0 = Monday … 6 = Sunday"));
        }
        // The first day of the week: a weekly allowance on a locked rule
        // must not renew early, so it waits for every such lock. Even when
        // allowed, the week running now goes on until the new day comes
        // after its old end (never shorter, so no time is gained).
        let today = self.zoned(now).date();
        let week = old.week_start().settled(today);
        if new.week_starts_on == old.week_starts_on {
            new.week_transition = week.transition;
        } else {
            if let Some(i) = self.state.items.iter().find(|i| {
                matches!(
                    i.allowance,
                    stillwater_core::allowance::Allowance::Daily {
                        period: stillwater_core::allowance::Period::Week,
                        ..
                    }
                ) && i.is_locked(now, &self.tz)
            }) {
                return Err(locked(&format!(
                    "the first day of the week (rule {} ({}) has a weekly allowance)",
                    i.id, i.name
                )));
            }
            let moved = week.change_to(new.week_starts_on, today);
            new.week_transition = moved.transition;
            info!(day = new.week_starts_on, ?moved.transition, "first day of the week changed");
        }
        if new.custom_lists != old.custom_lists {
            self.lists.check_now = true;
        }
        self.state.settings = new;
        self.runtime.usage.week = self.state.settings.week_start();
        info!(?change, "settings updated");
        self.persist()?;
        Ok(Reply::Done)
    }

    fn emergency_stop(&mut self, proof: Option<&Proof>, now: Timestamp) -> Res {
        let mut master = false;
        if let Some(Proof::Friend { password }) = proof {
            if !self.state.settings.friend_is_master {
                return Err(bad(
                    "the friend password is not set up as a master key (settings: friend_is_master)",
                ));
            }
            self.friend
                .verify(password, now)
                .map_err(|e| from_secret(&e))?;
            master = true;
        }
        if !master {
            let still_locked: Vec<String> = self
                .state
                .items
                .iter()
                .filter(|i| i.enabled && !i.is_finished(now) && i.is_locked(now, &self.tz))
                .map(|i| format!("{} ({})", i.id, i.name))
                .collect();
            if !still_locked.is_empty() {
                return Err((
                    ErrorCode::Locked,
                    format!("these items are locked: {}", still_locked.join(", ")),
                ));
            }
        }
        for i in &mut self.state.items {
            i.enabled = false;
        }
        warn!("emergency stop: every item disabled");
        self.persist()?;
        Ok(Reply::Done)
    }

    /// Setting or replacing the friend password. It ends device blocks and
    /// nuclear mode and opens friend locks, so while any of them depends
    /// on it only someone who knows the current one may change it, and a
    /// first one can't be set while it would open something closed.
    fn authorize_friend_change(
        &mut self,
        current: Option<&str>,
        now: Timestamp,
    ) -> Result<(), (ErrorCode, String)> {
        let device = self.runtime.device.as_ref().is_some_and(|d| d.active(now));
        let nuclear = self
            .backends
            .sysconf
            .as_ref()
            .and_then(|s| crate::nuclear::until(&s.files, now))
            .is_some();
        // A combined lock with a friend step depends on it too.
        let friend_lock = |l: Option<&Lock>| l.is_some_and(|l| l.has(StepKind::Friend));
        let protection = self.state.settings.protection_lock.as_ref();
        if !self.friend.is_set() {
            let closed_friend_lock = self
                .state
                .items
                .iter()
                .any(|i| friend_lock(i.lock.as_ref()) && i.is_locked(now, &self.tz))
                || (friend_lock(protection) && protection.is_some_and(|l| !l.is_open(now)));
            if device || nuclear || closed_friend_lock {
                return Err((
                    ErrorCode::Locked,
                    "a friend password can't be set while a device block, nuclear mode or a \
                     friend lock is running: it would be a way to end it"
                        .into(),
                ));
            }
            return Ok(());
        }
        if let Some(c) = current {
            return self.friend.verify(c, now).map_err(|e| from_secret(&e));
        }
        let in_use =
            device
                || nuclear
                || self.state.settings.friend_is_master
                || self.state.items.iter().any(|i| {
                    (!i.is_finished(now) || i.recurs(now)) && friend_lock(i.lock.as_ref())
                })
                || friend_lock(protection);
        if in_use {
            return Err((
                ErrorCode::Locked,
                "a friend password is already set and in use; give the current one to change it"
                    .into(),
            ));
        }
        Ok(())
    }

    fn uninstall_blocker(&self, now: Timestamp) -> Option<String> {
        if self
            .state
            .settings
            .protection_lock
            .as_ref()
            .is_some_and(|l| !l.is_open(now))
        {
            return Some("the protection lock is closed".into());
        }
        if self.runtime.device.as_ref().is_some_and(|d| d.active(now)) {
            return Some("a device block is running".into());
        }
        let locked: Vec<String> = self
            .state
            .items
            .iter()
            .filter(|i| i.is_locked(now, &self.tz))
            .map(|i| i.name.clone())
            .collect();
        if !locked.is_empty() {
            return Some(format!("locked items are in force: {}", locked.join(", ")));
        }
        None
    }

    // ------------------------------------------------------------------ enforcement

    /// One enforcement pass. Called every second.
    pub fn tick(&mut self) {
        let now = self.now();
        self.runtime.usage.week = self.state.settings.week_start();
        self.note_boot();
        self.autostart(now);
        self.reenable(now);
        self.extend_waiting_cycles(now);
        self.observe_network(now);
        self.settle_reentry(now);
        let eval = self.evaluation(now);

        // Website lists: start due downloads every 10 minutes (or at once
        // after a change), pick up finished ones every second.
        if self.lists.check_now || self.sysconf_ticks % 600 == 3 {
            let pinned = self.locked_presets(now).into_keys().collect();
            self.lists.check(&self.state.settings, &pinned, now);
        }
        if self.lists.poll() {
            self.reload_presets();
        }

        self.sync_hosts(&eval);

        self.enforce_device(now);

        // Apps.
        self.protect(now);
        self.enforce_processes(&eval, now);
        self.settle_held(&eval, now);
        self.count_in_force(&eval, now);

        // Watcher: policy snapshot and display.
        self.push_watch(&eval, now);

        self.announce(&eval, now);

        // Extension enforcement, every other second.
        if self.sysconf_ticks % 2 == 0 {
            self.enforce_browsers(now);
        }

        // Browser policies / firewall / resolver: every 5 s, or at once
        // after a settings change.
        self.sysconf_ticks = self.sysconf_ticks.wrapping_add(1);
        if self.sysconf_ticks % 5 == 1 || self.sysconf_rev != self.state_rev {
            self.sysconf_rev = self.state_rev;
            if let Some(sc) = self.backends.sysconf.as_mut() {
                sc.sync(&self.state.settings);
                if crate::nuclear::trial_pending(&sc.files)
                    && crate::nuclear::until(&sc.files, now).is_none()
                {
                    if let Err(e) = crate::nuclear::mark_trial(&sc.files, false) {
                        warn!(error = %e, "could not record the finished nuclear trial");
                    } else {
                        info!("nuclear trial finished");
                        self.backends.notifier.notify("Nuclear trial finished", "Admin rights are back. Check that sudo works; longer sessions are now allowed.", false);
                    }
                }
            }
        }

        // Housekeeping.
        self.expire_codes(now);
        self.end_sessions(now);
        self.clean_finished(now);
        if self
            .last_runtime_save
            .is_none_or(|t| now.duration_since(t) >= SignedDuration::from_secs(30))
        {
            self.save_runtime(now);
        }
    }

    /// Keep the managed hosts section in line with the policy. Recomputing
    /// is skipped while neither the policy nor the file has changed, which
    /// matters with large preset lists.
    fn sync_hosts(&mut self, eval: &Evaluation) {
        let blocking: Vec<ItemId> = eval
            .status
            .iter()
            .filter(|(_, s)| s.is_blocking())
            .map(|(id, _)| *id)
            .collect();
        let key: HostsKey = (self.state_rev, blocking);
        let fp = self.backends.hosts.fingerprint();
        if let Some((k, f)) = &self.hosts_synced
            && *k == key
            && fp.is_some()
            && *f == fp
        {
            return;
        }
        let domains: BTreeSet<String> = engine::hosts_domains(&self.state, eval, &self.presets);
        match hosts::sync(self.backends.hosts.as_mut(), &domains) {
            Ok(changed) => {
                if changed {
                    info!(entries = domains.len(), "hosts file updated");
                }
                self.hosts_entries = domains.len();
                self.hosts_synced = Some((key, self.backends.hosts.fingerprint()));
            }
            Err(e) => {
                warn!(error = %e, "could not update the hosts file");
                self.hosts_synced = None;
            }
        }
    }

    pub fn save_runtime(&mut self, now: Timestamp) {
        self.runtime.clock_high_water = self.clock.high_water;
        if let Err(e) = self.store.save_runtime(&self.runtime) {
            warn!(error = %e, "could not save runtime state");
        }
        self.last_runtime_save = Some(now);
    }

    /// Any lock (an item's or the settings lock) is closed right now.
    fn anything_locked(&self, now: Timestamp) -> bool {
        self.state
            .settings
            .protection_lock
            .as_ref()
            .is_some_and(|l| !l.is_open(now))
            || self.state.items.iter().any(|i| i.is_locked(now, &self.tz))
    }

    /// Presets used by items whose lock is closed (the same test as for
    /// editing the item), with the first such item's name. Lists behind
    /// them may only gain entries.
    fn locked_presets(&self, now: Timestamp) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for i in &self.state.items {
            if i.is_locked(now, &self.tz) {
                for p in &i.web.presets {
                    out.entry(p.clone())
                        .or_insert_with(|| format!("{} ({})", i.id, i.name));
                }
            }
        }
        out
    }

    fn warn_once(&mut self, key: String, title: &str, body: &str) {
        if self.protect_warned.insert(key) {
            self.backends.notifier.notify(title, body, false);
        }
    }

    /// Tamper tools, apps with their own web engine, browsers not allowed.
    fn protect(&mut self, now: Timestamp) {
        let s = self.state.settings.clone();
        let tamper = s.block_tamper_tools && self.anything_locked(now);
        let browsers = s.extension_enforcement && !s.allowed_browsers.is_empty();
        let engines =
            s.web_apps != stillwater_core::item::WebApps::Allow && self.sysconf_ticks % 30 == 7;
        if !tamper && !browsers && !engines {
            return;
        }
        let procs: Vec<ProcInfo> = self
            .backends
            .procs
            .list()
            .into_iter()
            .filter(|p| self.may_kill(p) && !self.terminating.contains_key(&p.pid))
            .collect();
        if engines {
            let live: std::collections::HashSet<i32> = procs.iter().map(|p| p.pid).collect();
            self.web_engines.retain(|pid, _| live.contains(pid));
            self.web_apps_seen.clear();
        }
        for p in &procs {
            let args = self.backends.procs.cmdline(p.pid).unwrap_or_default();
            if tamper && let Some(what) = crate::protect::tamper_tool(p, &args) {
                info!(pid = p.pid, comm = %p.comm, what, "closing a tool that could undo blocks");
                self.warn_once(
                    format!("tamper:{what}"),
                    &format!("{what} closed"),
                    "Tools that could undo rules stay closed while a lock is closed.",
                );
                self.terminate(p.pid, now);
                continue;
            }
            let browser = crate::browsers::identify(p);
            if browsers
                && let Some(b) = browser
                && !s.allowed_browsers.contains(b)
            {
                info!(
                    pid = p.pid,
                    browser = b,
                    "closing a browser that is not allowed"
                );
                let name = crate::guard::title(b);
                self.warn_once(
                    format!("browser:{b}"),
                    &format!("{name} is not allowed"),
                    "Only the browsers chosen in Stillwater's settings may run.",
                );
                self.terminate(p.pid, now);
                continue;
            }
            if engines
                && browser.is_none()
                && !crate::protect::engine_safe(p)
                && !args.iter().any(|a| a.starts_with("--type="))
            {
                let found = if let Some(v) = self.web_engines.get(&p.pid) {
                    v.clone()
                } else {
                    let v = self
                        .backends
                        .procs
                        .libraries(p.pid)
                        .and_then(|l| crate::protect::web_engine(&l))
                        .map(|e| (crate::protect::app_name(p, &args), e));
                    self.web_engines.insert(p.pid, v.clone());
                    v
                };
                let Some((app, engine)) = found else {
                    continue;
                };
                if s.web_app_exceptions.contains(&app) || s.web_app_exceptions.contains(&p.comm) {
                    continue;
                }
                self.web_apps_seen.insert(app.clone());
                let close = s.web_apps == stillwater_core::item::WebApps::Close;
                self.warn_once(
                    format!("engine:{app}"),
                    &format!("{app} can browse the web without Stillwater"),
                    &format!(
                        "It has its own web engine ({engine}).{} Add it to the exceptions in Settings → Protection if it is fine.",
                        if close { " It was closed." } else { "" }
                    ),
                );
                if close {
                    info!(pid = p.pid, %app, engine, "closing an app with its own web engine");
                    self.terminate(p.pid, now);
                }
            }
        }
    }

    /// On shutdown: let every app paused behind a prompt carry on (nothing
    /// would resume it otherwise; the prompt asks again once restarted).
    pub fn resume_held(&mut self) {
        let held = std::mem::take(&mut self.held);
        for (id, h) in held {
            for (pid, hp) in &h.pids {
                if self.held_state(*pid, hp.start) != HeldState::Gone {
                    self.backends.procs.signal(*pid, Signal::SIGCONT);
                }
            }
            info!(item = %id, "resumed held apps on shutdown");
        }
    }

    fn may_kill(&self, p: &ProcInfo) -> bool {
        p.pid > 1 && p.uid != 0 && (p.uid == self.owner_uid || p.uid >= 1000) && !is_protected(p)
    }

    fn enforce_processes(&mut self, eval: &Evaluation, now: Timestamp) {
        // Escalate earlier SIGTERMs.
        let due: Vec<i32> = self
            .terminating
            .iter()
            .filter(|(_, t)| **t <= now)
            .map(|(p, _)| *p)
            .collect();
        for pid in due {
            self.terminating.remove(&pid);
            if self.backends.procs.alive(pid) {
                self.backends.procs.signal(pid, Signal::SIGKILL);
                warn!(pid, "blocked app ignored SIGTERM; killed");
            }
        }
        if engine::blocking_app_rules(&self.state, eval).is_empty() {
            return;
        }
        for p in self.backends.procs.list() {
            if self.terminating.contains_key(&p.pid) || !self.may_kill(&p) {
                continue;
            }
            if self.held.values().any(|h| h.pids.contains_key(&p.pid)) {
                continue;
            }
            if let Some(item) = engine::process_verdict(&self.state, eval, &p) {
                // A program in a terminal keeps running unless its rule says
                // to close terminal programs: the watcher keeps its window
                // out of reach, and a gentle prompt still asks.
                let in_terminal = self.backends.procs.stat(p.pid).is_some_and(|s| s.tty != 0);
                let close = self
                    .state
                    .item(item)
                    .is_some_and(|i| i.close_terminal_programs);
                if in_terminal && !close {
                    self.ask_for_terminal(&p, item, eval, now);
                    continue;
                }
                self.hold_or_close(&p, item, eval, now);
            }
        }
    }

    /// A terminal program left running behind a gentle prompt: ask (the
    /// watcher keeps its window out of reach meanwhile).
    fn ask_for_terminal(&mut self, p: &ProcInfo, item: ItemId, eval: &Evaluation, now: Timestamp) {
        let gated = matches!(
            eval.status.get(&item),
            Some(stillwater_core::ItemStatus::Gated { .. })
        );
        if !gated || self.held.contains_key(&item) {
            return;
        }
        self.open_prompt(item, now);
        info!(pid = p.pid, comm = %p.comm, %item, "asking about a terminal program (left running)");
        self.held.insert(
            item,
            HeldApps {
                pids: BTreeMap::new(),
                app: p.comm.clone(),
                since: now,
                acked: false,
                closed: false,
                terminal: true,
            },
        );
    }

    /// A blocked app was found. Behind a gentle prompt with a short wait it
    /// is paused while Stillwater asks; otherwise it is closed.
    fn hold_or_close(&mut self, p: &ProcInfo, item: ItemId, eval: &Evaluation, now: Timestamp) {
        let gated = matches!(
            eval.status.get(&item),
            Some(stillwater_core::ItemStatus::Gated { .. })
        );
        if gated {
            let wait_left = i64::try_from(self.open_prompt(item, now)).unwrap_or(i64::MAX);
            let name = p
                .flatpak_id
                .as_deref()
                .and_then(|f| f.rsplit('.').next())
                .unwrap_or(&p.comm)
                .to_owned();
            // A program in a terminal can't be paused and carried on (its
            // shell takes the terminal back): close it and ask; once let
            // in, it is started again.
            let in_terminal = self.backends.procs.stat(p.pid).is_some_and(|s| s.tty != 0);
            if in_terminal && wait_left <= HOLD_MAX_WAIT_SECS {
                info!(pid = p.pid, comm = %p.comm, %item, "closing a terminal program behind a gentle prompt");
                self.terminate(p.pid, now);
                let h = self.held.entry(item).or_insert_with(|| HeldApps {
                    pids: BTreeMap::new(),
                    app: name,
                    since: now,
                    acked: false,
                    closed: true,
                    terminal: false,
                });
                h.closed = true;
                return;
            }
            if wait_left <= HOLD_MAX_WAIT_SECS {
                if self.backends.procs.signal(p.pid, Signal::SIGSTOP) {
                    info!(pid = p.pid, comm = %p.comm, %item, "holding app behind a gentle prompt");
                    let start = self.backends.procs.stat(p.pid).map(|s| s.start_time);
                    let h = self.held.entry(item).or_insert_with(|| HeldApps {
                        pids: BTreeMap::new(),
                        app: name,
                        since: now,
                        acked: false,
                        closed: false,
                        terminal: false,
                    });
                    h.pids.insert(
                        p.pid,
                        HeldPid {
                            start,
                            restopped: 0,
                            seen_stopped: false,
                        },
                    );
                }
                return;
            }
            let item_name = self
                .state
                .item(item)
                .map_or_else(String::new, |i| i.name.clone());
            self.backends.notifier.notify_replacing(
                &format!("prompt-wait-{item}"),
                &format!("{name} is behind a prompt"),
                &format!(
                    "“{item_name}” makes you wait {} more before you can open it. The wait keeps running.",
                    fmt_wait(wait_left)
                ),
                false,
            );
        }
        info!(pid = p.pid, comm = %p.comm, flatpak = ?p.flatpak_id, %item, "closing blocked app");
        self.terminate(p.pid, now);
    }

    fn terminate(&mut self, pid: i32, now: Timestamp) {
        if self.backends.procs.signal(pid, Signal::SIGTERM) {
            let at = now
                .checked_add(SignedDuration::from_secs(KILL_GRACE_SECS))
                .unwrap_or(now);
            self.terminating.insert(pid, at);
        }
    }

    /// Where a held process is now. A pid whose start time changed is a
    /// different process (the held one exited and the pid was reused).
    fn held_state(&self, pid: i32, start: Option<u64>) -> HeldState {
        match self.backends.procs.stat(pid) {
            Some(st) if start.is_some_and(|s| s != st.start_time) => HeldState::Gone,
            Some(st) if st.stopped() => HeldState::Stopped,
            Some(st) if matches!(st.state, 'Z' | 'X') => HeldState::Gone,
            Some(st) if st.state == 'D' => HeldState::Waiting,
            Some(_) => HeldState::Running,
            // No stat to read: trust the pause while the pid lives.
            None if self.backends.procs.alive(pid) => HeldState::Stopped,
            None => HeldState::Gone,
        }
    }

    /// Resume held apps once their session starts; close them when the
    /// question goes unanswered or the item no longer lets anyone in.
    ///
    /// Every tick, held apps are checked to still be paused. One found
    /// running (continued behind Stillwater's back with `kill -CONT`) is
    /// paused again; the second time it is closed.
    fn settle_held(&mut self, eval: &Evaluation, now: Timestamp) {
        let ids: Vec<ItemId> = self.held.keys().copied().collect();
        for id in ids {
            let Some(mut h) = self.held.get(&id).cloned() else {
                continue;
            };
            let states: Vec<(i32, HeldState)> = h
                .pids
                .iter()
                .map(|(pid, hp)| (*pid, self.held_state(*pid, hp.start)))
                .collect();
            let age = now.duration_since(h.since).as_secs();
            let wait = self
                .state
                .item(id)
                .and_then(|i| i.prompt.as_ref())
                .map_or(0, |p| i64::from(p.wait_secs));
            let status = eval.status.get(&id);
            let resume = matches!(status, Some(stillwater_core::ItemStatus::Allowed { .. }))
                || !status.is_some_and(stillwater_core::ItemStatus::blocks_apps);
            if resume {
                for (pid, state) in &states {
                    if *state != HeldState::Gone {
                        self.backends.procs.signal(*pid, Signal::SIGCONT);
                    }
                }
                info!(item = %id, "resumed held apps");
                self.held.remove(&id);
                continue;
            }
            for (pid, state) in states {
                let seen = h.pids.get(&pid).is_some_and(|hp| hp.seen_stopped);
                match state {
                    HeldState::Stopped => {
                        if let Some(hp) = h.pids.get_mut(&pid) {
                            hp.seen_stopped = true;
                        }
                    }
                    HeldState::Running if !seen => {
                        // The first pause may not have landed yet.
                        self.backends.procs.signal(pid, Signal::SIGSTOP);
                    }
                    HeldState::Gone => {
                        h.pids.remove(&pid);
                    }
                    HeldState::Waiting => {
                        self.backends.procs.signal(pid, Signal::SIGSTOP);
                    }
                    HeldState::Running => {
                        let first = h.pids.get_mut(&pid).is_some_and(|hp| {
                            hp.restopped += 1;
                            hp.restopped == 1
                        });
                        if first {
                            warn!(pid, item = %id, "held app was running again; pausing it again");
                            self.backends.procs.signal(pid, Signal::SIGSTOP);
                            continue;
                        }
                        h.pids.remove(&pid);
                        warn!(pid, item = %id, "held app keeps being continued; closing it");
                        self.terminate(pid, now);
                        self.backends.notifier.notify_replacing(
                            &format!("held-resumed-{id}"),
                            &format!("{} was closed", h.app),
                            "It kept running while waiting behind a gentle prompt. Answer the prompt in Stillwater to use it.",
                            false,
                        );
                    }
                }
            }
            if h.pids.is_empty() && !h.closed && !h.terminal {
                self.held.remove(&id);
                continue;
            }
            self.held.insert(id, h.clone());
            let still_gated = matches!(status, Some(stillwater_core::ItemStatus::Gated { .. }));
            let unanswered = (!h.acked && age > HOLD_ACK_SECS) || age > wait + PROMPT_GRACE_SECS;
            if !still_gated || unanswered {
                if !h.acked && still_gated && !h.terminal {
                    self.backends.notifier.notify(
                        &format!("{} was closed", h.app),
                        "It is behind a gentle prompt, but no Stillwater window answered. Is the Stillwater tray running?",
                        false,
                    );
                }
                self.close_held(id, now);
            }
        }
    }

    fn close_held(&mut self, id: ItemId, now: Timestamp) {
        if let Some(h) = self.held.remove(&id) {
            for (pid, hp) in h.pids {
                if self.held_state(pid, hp.start) != HeldState::Gone {
                    self.terminate(pid, now);
                    // A paused process only acts on SIGTERM once it runs again.
                    self.backends.procs.signal(pid, Signal::SIGCONT);
                }
            }
        }
    }

    /// Notifications: a scheduled block is about to start; a Pomodoro
    /// phase changed.
    fn announce(&mut self, eval: &Evaluation, now: Timestamp) {
        let lead = usize::try_from(self.state.settings.warn_before_block_minutes).unwrap_or(0);
        let mut msgs = Vec::new();
        for item in &self.state.items {
            let status = eval.status.get(&item.id);
            let soon = matches!(status, Some(stillwater_core::ItemStatus::Scheduled { starts_in_minutes: Some(m) }) if *m > 0 && *m <= lead);
            if let stillwater_core::Schedule::Cycle(c) = &item.schedule {
                use stillwater_core::schedule::CyclePhase as P;
                let blocking = status.is_some_and(stillwater_core::ItemStatus::is_blocking);
                let phase = c.phase_at(now).filter(|_| item.enabled);
                let kind = match phase {
                    Some(P::Work { .. }) => 1,
                    Some(P::Break { .. }) => 2,
                    Some(P::Waiting { .. }) => 3,
                    None => 0,
                };
                let before = self.cycle_status.insert(item.id, kind);
                if before.is_some_and(|b| b != kind) {
                    let (round, _, left) = c.phase(now).unwrap_or((0, false, 0));
                    msgs.push(if let Some(P::Waiting { round }) = phase {
                        (
                            "Break over".to_owned(),
                            format!(
                                "Ready for round {round} of {}? Press Start on “{}” in Stillwater.",
                                c.rounds, item.name
                            ),
                        )
                    } else if blocking {
                        (
                            format!("Focus: round {round} of {}", c.rounds),
                            format!(
                                "Back to work — “{}” is blocked for {} minutes.",
                                item.name,
                                (left + 59) / 60
                            ),
                        )
                    } else if c.phase(now).is_some() {
                        (
                            "Break time".to_owned(),
                            format!("“{}” is open for {} minutes.", item.name, (left + 59) / 60),
                        )
                    } else {
                        (
                            "Focus session done".to_owned(),
                            format!("“{}” finished all {} rounds.", item.name, c.rounds),
                        )
                    });
                }
                continue;
            }
            if soon && self.warned.insert(item.id) {
                if let Some(stillwater_core::ItemStatus::Scheduled {
                    starts_in_minutes: Some(m),
                }) = status
                {
                    msgs.push((
                        "Block starting soon".to_owned(),
                        format!(
                            "“{}” starts blocking in {m} minute{}.",
                            item.name,
                            if *m == 1 { "" } else { "s" }
                        ),
                    ));
                }
            } else if !soon {
                self.warned.remove(&item.id);
            }
        }
        self.cycle_status
            .retain(|id, _| eval.status.contains_key(id));
        for (t, b) in msgs {
            self.backends.notifier.notify(&t, &b, false);
        }
    }

    /// Close browsers that run without a live, genuine extension (when the
    /// setting is on), after a warning.
    /// Private windows are allowed but an extension cannot run in them:
    /// ask once for "Allow in Incognito", and replace that note with a
    /// thank-you when it is turned on.
    /// A browser still runs an older copy of the extension (browsers hold
    /// updates back while an extension is busy, and older copies don't
    /// ask for them): tell the user once to restart the browser.
    fn stale_extensions(&mut self, list: &[ExtensionReport]) {
        let Some(latest) = self.watch.extension_version.clone() else {
            return;
        };
        for r in list {
            if !version_older(&r.version, &latest)
                || !self
                    .watch
                    .stale_warned
                    .insert((r.browser.clone(), r.version.clone()))
            {
                continue;
            }
            let name = crate::guard::title(&r.browser);
            info!(browser = %r.browser, running = %r.version, %latest, "browser runs an old extension");
            self.backends.notifier.notify_replacing(
                "extension-update",
                &format!("Restart {name} to update Stillwater"),
                &format!(
                    "{name} is still running Stillwater's extension {} (installed: {latest}). Until it restarts, newer features such as gentle prompts on websites don't work there.",
                    r.version
                ),
                false,
            );
        }
    }

    fn incognito_changes(&mut self, list: &[ExtensionReport]) {
        if self.state.settings.private_windows
            != stillwater_core::item::PrivateWindows::WithExtension
        {
            self.watch.incognito_missing.clear();
            return;
        }
        for r in list {
            let name = crate::guard::title(&r.browser);
            if r.incognito_allowed {
                if self.watch.incognito_missing.remove(&r.browser) {
                    info!(browser = %r.browser, "extension allowed in private windows");
                    self.backends.notifier.notify_replacing(
                        INCOGNITO_NOTE,
                        "Stillwater's extension has been allowed in incognito windows!",
                        "Carry on. (:",
                        false,
                    );
                }
            } else if self.watch.incognito_missing.insert(r.browser.clone()) {
                self.backends.notifier.notify_replacing(
                    INCOGNITO_NOTE,
                    &format!("Allow Stillwater in {name}'s private windows"),
                    &if r.browser == "firefox" {
                        "Open about:addons → Stillwater → Run in Private Windows: Allow.".to_owned()
                    } else {
                        format!("Open {}://extensions → Stillwater → Details and turn on \"Allow in Incognito\".", r.browser)
                    },
                    false,
                );
            }
        }
    }

    fn enforce_browsers(&mut self, now: Timestamp) {
        use crate::guard::{Requirements, VerifiedExtension};
        if !self.state.settings.extension_enforcement {
            self.guard.reset();
            return;
        }
        let procs: Vec<crate::browsers::BrowserProc> = self
            .backends
            .procs
            .list()
            .into_iter()
            .filter(|p| self.may_kill(p))
            .filter_map(|p| {
                let cmd = self.backends.procs.cmdline(p.pid);
                crate::browsers::classify(&p, cmd.as_deref())
            })
            .collect();
        // Only connections the daemon attested count, re-identified here.
        let received = self.watch.extensions_at.unwrap_or(Timestamp::UNIX_EPOCH);
        let exts: Vec<VerifiedExtension> = self
            .watch
            .extensions
            .iter()
            .filter_map(|r| {
                let p = self.backends.procs.get(r.pid?)?;
                let browser = crate::browsers::identify(&p)?;
                let age = SignedDuration::from_secs(
                    i64::try_from(r.seconds_since_seen).unwrap_or(i64::MAX / 2),
                );
                Some(VerifiedExtension {
                    browser,
                    last_seen: received.checked_sub(age).unwrap_or(Timestamp::UNIX_EPOCH),
                    incognito_allowed: r.incognito_allowed,
                    install_type: r.install_type.clone(),
                })
            })
            .collect();
        let req = Requirements {
            incognito: self.state.settings.private_windows
                == stillwater_core::item::PrivateWindows::WithExtension,
            policy_install: self
                .backends
                .sysconf
                .as_ref()
                .is_some_and(crate::sysconfig::SystemConfig::expects_policy_install),
        };
        let actions = self.guard.check(now, &procs, &exts, req);
        for (title, body) in actions.notify {
            warn!(%title, %body, "browser out of compliance");
            if body.contains("private windows") {
                self.backends
                    .notifier
                    .notify_replacing(INCOGNITO_NOTE, &title, &body, true);
            } else {
                self.backends.notifier.notify(&title, &body, true);
            }
        }
        for (pid, browser, why) in actions.close {
            if self.terminating.contains_key(&pid) {
                continue;
            }
            warn!(pid, browser, %why, "closing browser");
            if self.backends.procs.signal(pid, Signal::SIGTERM) {
                let at = now
                    .checked_add(SignedDuration::from_secs(KILL_GRACE_SECS * 2))
                    .unwrap_or(now);
                self.terminating.insert(pid, at);
            }
        }
    }

    fn expire_codes(&mut self, now: Timestamp) {
        self.pending_codes.retain(|_, c| c.expires > now);
    }

    /// Close gentle-prompt sessions whose time is up, with a notice.
    fn end_sessions(&mut self, now: Timestamp) {
        let ended: Vec<(ItemId, String)> = self
            .runtime
            .usage
            .sessions
            .iter()
            .filter(|(_, s)| s.until <= now)
            .map(|(id, s)| (*id, s.intent.clone()))
            .collect();
        if ended.is_empty() {
            return;
        }
        self.runtime.usage.end_sessions(now);
        for (id, intent) in ended {
            let name = self
                .state
                .item(id)
                .map_or_else(String::new, |i| i.name.clone());
            let body = if intent.is_empty() {
                "Your session is over.".to_owned()
            } else {
                format!("Your session is over. You came to: {intent}")
            };
            self.backends
                .notifier
                .notify(&format!("Time's up: {name}"), &body, false);
        }
        self.save_runtime(now);
    }

    /// Remove one-shot items (quick blocks, sessions) a while after they
    /// ended. Items that turn themselves on again are never removed.
    fn clean_finished(&mut self, now: Timestamp) {
        let cutoff = now
            .checked_sub(SignedDuration::from_hours(FINISHED_RETENTION_HOURS))
            .unwrap_or(now);
        let keep_from = self.dates_kept_from(now);
        let mut pruned = false;
        for i in &mut self.state.items {
            pruned |= i.prune_dates_before(keep_from);
        }
        if pruned {
            self.state_rev += 1;
            info!("dropped past dates from schedules");
            if let Err(e) = self.store.save_state(&self.state) {
                warn!(error = %e, "could not save state");
            }
        }
        let before = self.state.items.len();
        self.state
            .items
            .retain(|i| i.ends_at.is_none_or(|e| e > cutoff) || i.recurs(now));
        if self.state.items.len() != before {
            self.state_rev += 1;
            info!(
                removed = before - self.state.items.len(),
                "cleaned up finished items"
            );
            let ids: BTreeSet<ItemId> = self.state.items.iter().map(|i| i.id).collect();
            self.runtime.usage.retain(|id| ids.contains(&id));
            if let Err(e) = self.store.save_state(&self.state) {
                warn!(error = %e, "could not save state");
            }
        }
    }

    /// Items blocking because of a re-entry wait right now, and until when.
    fn reentry_holds(&self, eval: &Evaluation, now: Timestamp) -> BTreeMap<ItemId, Timestamp> {
        let z = self.zoned(now);
        self.state
            .items
            .iter()
            .filter(|i| {
                eval.status
                    .get(&i.id)
                    .is_some_and(stillwater_core::ItemStatus::is_blocking)
            })
            .filter_map(|i| {
                let u = self.runtime.usage.reentry_until(i, &z)?;
                (u > now).then_some((i.id, u))
            })
            .collect()
    }

    fn push_watch(&mut self, eval: &Evaluation, now: Timestamp) {
        let Some(tx) = self.watch.tx.clone() else {
            return;
        };
        let mut msgs = Vec::new();
        let key = (
            self.state_rev,
            eval.status
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect::<Vec<_>>(),
        );
        let snapshot_changed = self.watch.last_key.as_ref() != Some(&key);
        // Look for the graphical session every 5 seconds.
        let mut display_changed = false;
        if self.watch.ticks % 5 == 0 {
            let found = session::find_display(self.backends.procs.as_ref(), self.owner_uid);
            if let (Some(d), Some(uid)) = (&found, self.watch.watcher_uid) {
                let dest = self.watch.run_dir.join("xauth");
                if let Err(e) = session::share_xauthority(&d.xauthority, &dest, uid) {
                    warn!(error = %e, "could not share the X cookie with the watcher");
                }
            }
            display_changed = found != self.watch.display;
            self.watch.display = found;
        }
        self.watch.ticks = self.watch.ticks.wrapping_add(1);
        if !snapshot_changed && !display_changed {
            return;
        }
        self.watch.last_key = Some(key);
        msgs.push(ToWatch::Snapshot(Snapshot {
            rev: self.state_rev,
            state: self.state.clone(),
            status: eval.status.clone(),
            presets_rev: self.presets_rev,
            reentry: self.reentry_holds(eval, now),
        }));
        msgs.push(match &self.watch.display {
            Some(d) => ToWatch::Display {
                display: d.display.clone(),
                xauthority: self
                    .watch
                    .run_dir
                    .join("xauth")
                    .to_string_lossy()
                    .into_owned(),
            },
            None => ToWatch::NoDisplay,
        });
        tx.send_replace(msgs);
    }

    /// A message from the watcher. Returns a reply to send back, if any.
    pub fn handle_watch(&mut self, msg: FromWatch) -> Option<ToWatch> {
        match msg {
            FromWatch::Activity { entries } => {
                let keep = self.state.settings.stats_keep_days;
                if keep > 0 {
                    let now = self.now();
                    let today = self.zoned(now).date();
                    let stats = crate::stats::Stats::new(&self.store.dir);
                    let entries: Vec<_> = entries.into_iter().take(500).collect();
                    if let Err(e) = stats.add(today, &entries) {
                        warn!(error = %e, "could not save usage statistics");
                    }
                    if self.stats_pruned != Some(today) {
                        stats.prune(keep, today);
                        self.stats_pruned = Some(today);
                    }
                }
                None
            }
            FromWatch::Usage { items } => {
                let now = self.now();
                let z = self.zoned(now);
                let mut entries = false;
                for (id, secs) in items {
                    if let Some(i) = self.state.item(id) {
                        entries |= self.runtime.usage.record_item(i, secs.min(60), &z);
                        if secs > 0 {
                            self.last_used.insert(id, now);
                        }
                    }
                }
                self.last_used.retain(|_, t| {
                    now.duration_since(*t).as_secs() <= stillwater_proto::IN_USE_SECS
                });
                // A re-entry wait must not get shorter by a restart: keep
                // the last use on disk.
                if entries {
                    self.save_runtime(now);
                }
                None
            }
            FromWatch::Close { pid, item, reason } => {
                let now = self.now();
                let eval = self.evaluation(now);
                // Only act if that item really is blocking and has window rules.
                let legit = self.state.item(item).is_some_and(|i| {
                    eval.status
                        .get(&item)
                        .is_some_and(stillwater_core::ItemStatus::blocks_apps)
                        && i.apps.iter().any(|a| !a.is_process_rule())
                });
                if let (true, Some(p)) = (legit, self.backends.procs.get(pid))
                    && self.may_kill(&p)
                    && !self.terminating.contains_key(&pid)
                    && !self.held.values().any(|h| h.pids.contains_key(&pid))
                {
                    info!(pid, comm = %p.comm, %item, %reason, "blocked window's app");
                    self.hold_or_close(&p, item, &eval, now);
                }
                None
            }
            FromWatch::Extensions { list } => {
                self.incognito_changes(&list);
                self.stale_extensions(&list);
                self.watch.extensions = list;
                self.watch.extensions_at = Some(self.now());
                None
            }
            FromWatch::BreakAsked { item } => {
                let now = self.now();
                self.break_asks
                    .retain(|_, t| now.duration_since(*t) < SignedDuration::from_secs(60));
                if self.state.item(item).is_some_and(|i| i.breaks.is_some()) {
                    self.break_asks.insert(item, now);
                }
                None
            }
            FromWatch::PromptOpened { item } => {
                let now = self.now();
                self.open_prompt(item, now);
                None
            }
            FromWatch::StartSession {
                fid,
                item,
                minutes,
                intent,
            } => {
                let now = self.now();
                let (ok, message) = match self.start_session(item, minutes, &intent, now) {
                    Ok(_) => (true, String::new()),
                    Err((_, m)) => (false, m),
                };
                Some(ToWatch::SessionResult { fid, ok, message })
            }
            FromWatch::WhoOwnsPort { port } => {
                let pid = stillwater_sys::net::local_tcp_owner(port);
                let browser = pid
                    .and_then(|p| self.backends.procs.get(p))
                    .and_then(|p| crate::browsers::identify(&p).map(str::to_owned));
                Some(ToWatch::PortOwner { port, pid, browser })
            }
        }
    }
}

/// `a` is an older dotted version than `b`.
fn version_older(a: &str, b: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> { v.split('.').map(|x| x.parse().unwrap_or(0)).collect() };
    let (a, b) = (parse(a), parse(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x < y;
        }
    }
    false
}

fn fmt_wait(secs: i64) -> String {
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m} min")
    } else {
        format!("{} min", m.max(1))
    }
}

/// An autostart item whose last run is over goes back to waiting for its
/// next start (as when it was created).
fn between_runs(item: &mut BlockItem, now: Timestamp) {
    if item.is_finished(now) && item.recurs(now) {
        item.enabled = false;
        item.ends_at = None;
    }
}

fn not_found(id: ItemId) -> (ErrorCode, String) {
    (ErrorCode::NotFound, format!("no rule {id}"))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use stillwater_core::web::WebPattern;
    use stillwater_core::{AppPattern, ItemStatus};
    use stillwater_proto::Request as R;
    use stillwater_sys::clock::FakeClock;
    use stillwater_sys::hosts::FakeHosts;
    use stillwater_sys::procs::FakeProcs;

    struct Shared<T>(Arc<Mutex<T>>);

    impl<T> Clone for Shared<T> {
        fn clone(&self) -> Self {
            Self(self.0.clone())
        }
    }

    impl ClockSource for Shared<FakeClock> {
        fn wall(&self) -> Timestamp {
            self.0.lock().map_or(Timestamp::UNIX_EPOCH, |c| c.wall)
        }
        fn boottime(&self) -> SignedDuration {
            self.0.lock().map(|c| c.boot).unwrap_or_default()
        }
        fn ntp_synced(&self) -> bool {
            self.0.lock().is_ok_and(|c| c.synced)
        }
    }
    impl HostsBackend for Shared<FakeHosts> {
        fn read(&self) -> std::io::Result<String> {
            Ok(self.0.lock().map(|h| h.content.clone()).unwrap_or_default())
        }
        fn write(&mut self, content: &str) -> std::io::Result<()> {
            if let Ok(mut h) = self.0.lock() {
                h.content = content.to_owned();
            }
            Ok(())
        }
    }
    impl ProcessTable for Shared<FakeProcs> {
        fn list(&self) -> Vec<ProcInfo> {
            self.0.lock().map(|p| p.list()).unwrap_or_default()
        }
        fn signal(&mut self, pid: i32, sig: Signal) -> bool {
            self.0.lock().is_ok_and(|mut p| p.signal(pid, sig))
        }
        fn alive(&self, pid: i32) -> bool {
            self.0.lock().is_ok_and(|p| p.alive(pid))
        }
        fn cmdline(&self, pid: i32) -> Option<Vec<String>> {
            self.0.lock().ok().and_then(|p| p.cmdline(pid))
        }
        fn stat(&self, pid: i32) -> Option<stillwater_sys::procs::ProcStat> {
            self.0.lock().ok().and_then(|p| p.stat(pid))
        }
    }

    struct Rig {
        d: Daemon,
        clock: Shared<FakeClock>,
        hosts: Shared<FakeHosts>,
        procs: Shared<FakeProcs>,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            std::fs::create_dir_all(dir.path().join("secrets")).ok();
            let clock = Shared(Arc::new(Mutex::new(FakeClock {
                wall: Timestamp::from_second(1_800_000_000).unwrap_or(Timestamp::UNIX_EPOCH),
                boot: SignedDuration::from_secs(100),
                synced: false,
            })));
            let hosts = Shared(Arc::new(Mutex::new(FakeHosts {
                content: "127.0.0.1 localhost\n".into(),
                writes: 0,
            })));
            let procs = Shared(Arc::new(Mutex::new(FakeProcs::default())));
            let backends = Backends {
                hosts: Box::new(hosts.clone()),
                procs: Box::new(procs.clone()),
                clock: Box::new(clock.clone()),
                notifier: Box::new(stillwater_sys::notify::LogNotifier::default()),
                sysconf: None,
                net: Box::new(stillwater_sys::netid::FakeNetwork::default()),
            };
            let mut d = Daemon::new(
                Store {
                    dir: dir.path().to_owned(),
                },
                PresetLibrary::new(),
                1000,
                backends,
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
            d.tz = TimeZone::UTC;
            Self {
                d,
                clock,
                hosts,
                procs,
                _dir: dir,
            }
        }

        /// Advance both clocks by `secs` and tick.
        fn advance(&mut self, secs: i64) {
            if let Ok(mut c) = self.clock.0.lock() {
                c.wall = c
                    .wall
                    .checked_add(SignedDuration::from_secs(secs))
                    .unwrap_or(c.wall);
                c.boot += SignedDuration::from_secs(secs);
            }
            self.d.tick();
        }

        fn ok(&mut self, r: R) -> Reply {
            match self.d.handle(r) {
                Response::Ok { reply } => reply,
                Response::Error { code, message } => {
                    unreachable!("expected ok, got {code:?}: {message}")
                }
            }
        }

        fn err(&mut self, r: R) -> ErrorCode {
            match self.d.handle(r) {
                Response::Ok { reply } => unreachable!("expected an error, got {reply:?}"),
                Response::Error { code, .. } => code,
            }
        }

        fn hosts(&self) -> String {
            self.hosts
                .0
                .lock()
                .map(|h| h.content.clone())
                .unwrap_or_default()
        }

        fn now(&self) -> Timestamp {
            self.clock
                .0
                .lock()
                .map_or(Timestamp::UNIX_EPOCH, |c| c.wall)
        }

        fn create(&mut self, item: BlockItem) -> ItemId {
            match self.ok(R::CreateItem { item }) {
                Reply::Created { id } => id,
                r => unreachable!("{r:?}"),
            }
        }

        fn get(&mut self, id: ItemId) -> ItemView {
            match self.ok(R::GetItem { id }) {
                Reply::Item(v) => v,
                r => unreachable!("{r:?}"),
            }
        }
    }

    fn wp(s: &str) -> WebPattern {
        WebPattern::parse(s).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn item(name: &str, sites: &[&str]) -> BlockItem {
        let mut i = BlockItem::new(ItemId(0), name);
        i.web.block = sites.iter().map(|s| wp(s)).collect();
        i
    }

    #[test]
    fn quick_block_writes_hosts_and_expires() {
        let mut r = Rig::new();
        let mut i = item("quick", &["reddit.com"]);
        i.ends_at = r.now().checked_add(SignedDuration::from_mins(60)).ok();
        r.create(i);
        r.advance(1);
        assert!(r.hosts().contains("0.0.0.0 reddit.com"));
        // Tampering is repaired on the next tick.
        if let Ok(mut h) = r.hosts.0.lock() {
            h.content = "127.0.0.1 localhost\n".into();
        }
        r.advance(1);
        assert!(r.hosts().contains("0.0.0.0 reddit.com"));
        r.advance(3600);
        assert!(!r.hosts().contains("reddit.com"));
        assert!(r.hosts().starts_with("127.0.0.1 localhost\n"));
    }

    #[test]
    fn locked_item_can_tighten_but_not_loosen() {
        let mut r = Rig::new();
        let mut i = item("locked", &["reddit.com"]);
        let until = r
            .now()
            .checked_add(SignedDuration::from_hours(2))
            .unwrap_or(r.now());
        i.lock = Some(Lock {
            kinds: vec![LockKind::Until { at: until }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        let id = r.create(i);
        let mut v = r.get(id).item;
        v.web.block.insert(wp("x.com"));
        r.ok(R::UpdateItem { item: v.clone() });
        let mut loosened = v.clone();
        loosened.web.block.remove(&wp("reddit.com"));
        assert_eq!(
            r.err(R::UpdateItem {
                item: loosened.clone()
            }),
            ErrorCode::Locked
        );
        assert_eq!(r.err(R::DeleteItem { id }), ErrorCode::Locked);
        assert_eq!(r.err(R::Pause { id, minutes: 5 }), ErrorCode::Locked);
        // Swapping the lock for a weaker one is a loosening too.
        let mut weaker = v.clone();
        weaker.lock = Some(Lock {
            kinds: vec![LockKind::Code { length: 8 }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        assert_eq!(r.err(R::UpdateItem { item: weaker }), ErrorCode::Locked);
        // Setting the clock back does not help.
        if let Ok(mut c) = r.clock.0.lock() {
            c.wall = c
                .wall
                .checked_add(SignedDuration::from_hours(3))
                .unwrap_or(c.wall);
        }
        assert_eq!(
            r.err(R::UpdateItem {
                item: loosened.clone()
            }),
            ErrorCode::Locked
        );
        // Real time passing does.
        r.advance(2 * 3600);
        r.ok(R::UpdateItem { item: loosened });
    }

    #[test]
    fn code_lock_flow() {
        let mut r = Rig::new();
        let mut i = item("code", &["x.com"]);
        i.lock = Some(Lock {
            kinds: vec![LockKind::Code { length: 16 }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        let id = r.create(i);
        let t = LockTarget::Item(id);
        assert_eq!(
            r.err(R::Unlock {
                target: t,
                proof: Some(Proof::Code {
                    code: "nope".into()
                }),
                proofs: None
            }),
            ErrorCode::BadRequest
        );
        let Reply::Unlock(UnlockInfo::Code { code, .. }) = r.ok(R::RequestUnlock {
            target: t,
            steps: false,
        }) else {
            unreachable!()
        };
        assert_eq!(code.len(), 16);
        // A wrong answer burns the code.
        assert_eq!(
            r.err(R::Unlock {
                target: t,
                proof: Some(Proof::Code {
                    code: "x".repeat(16)
                }),
                proofs: None
            }),
            ErrorCode::WrongProof
        );
        assert_eq!(
            r.err(R::Unlock {
                target: t,
                proof: Some(Proof::Code { code: code.clone() }),
                proofs: None
            }),
            ErrorCode::BadRequest
        );
        let Reply::Unlock(UnlockInfo::Code { code, .. }) = r.ok(R::RequestUnlock {
            target: t,
            steps: false,
        }) else {
            unreachable!()
        };
        r.ok(R::Unlock {
            target: t,
            proof: Some(Proof::Code { code }),
            proofs: None,
        });
        r.ok(R::Pause { id, minutes: 10 });
        assert!(matches!(r.get(id).status, ItemStatus::Paused { .. }));
    }

    #[test]
    fn restart_and_schedule_locks() {
        let mut r = Rig::new();
        r.d.boot_id = Some("boot-a".into());
        let mut i = item("restart", &["x.com"]);
        i.lock = Some(Lock::new(LockKind::Restart).unwrap_or_else(|e| unreachable!("{e}")));
        let id = r.create(i);
        r.advance(1);
        assert_eq!(r.err(R::Pause { id, minutes: 5 }), ErrorCode::Locked);
        // A reboot opens it.
        r.d.boot_id = Some("boot-b".into());
        r.advance(1);
        r.ok(R::Pause { id, minutes: 5 });

        let start = r.d.now();
        let mut i = item("sched", &["y.com"]);
        i.schedule = stillwater_core::Schedule::Cycle(stillwater_core::schedule::Cycle {
            start,
            work_minutes: 10,
            break_minutes: 10,
            rounds: 1,
            long_break_minutes: 0,
            long_every: 0,
            auto_start: true,
            started_rounds: 0,
        });
        let mut lock =
            Lock::new(LockKind::Code { length: 8 }).unwrap_or_else(|e| unreachable!("{e}"));
        lock.hold_while_active = true;
        i.lock = Some(lock);
        let id = r.create(i);
        let t = LockTarget::Item(id);
        assert!(matches!(
            r.ok(R::RequestUnlock {
                target: t,
                steps: false,
            }),
            Reply::Unlock(UnlockInfo::Needs {
                needs: LockNeeds::OutsideSchedule
            })
        ));
        r.advance(11 * 60);
        assert!(matches!(
            r.ok(R::RequestUnlock {
                target: t,
                steps: false,
            }),
            Reply::Unlock(UnlockInfo::Code { .. })
        ));
    }

    #[test]
    fn locked_rule_refuses_a_day_off() {
        use jiff::civil::date;
        use stillwater_core::{Schedule, TimeRange, WeekSchedule};
        // The rig's clock: Friday 2027-01-15 08:00 UTC.
        let mut r = Rig::new();
        let mut i = item("weekdays", &["x.com"]);
        i.schedule = Schedule::Weekly(WeekSchedule::on_days(
            &[0, 1, 2, 3, 4],
            &[TimeRange::WHOLE_DAY],
        ));
        i.lock = Some(Lock::new(LockKind::OutsideSchedule).unwrap_or_else(|e| unreachable!("{e}")));
        let id = r.create(i);
        r.advance(1);
        let with_date = |r: &Rig, d, ranges: Vec<TimeRange>| {
            let mut i =
                r.d.state
                    .item(id)
                    .cloned()
                    .unwrap_or_else(|| unreachable!());
            if let Schedule::Weekly(w) = &mut i.schedule {
                w.dates.insert(d, ranges);
            }
            i
        };
        // Monday off: refused while locked.
        let off = with_date(&r, date(2027, 1, 18), Vec::new());
        assert_eq!(r.err(R::UpdateItem { item: off }), ErrorCode::Locked);
        // Saturday extra: fine.
        let sat = with_date(&r, date(2027, 1, 16), vec![TimeRange::WHOLE_DAY]);
        r.ok(R::UpdateItem { item: sat });
        // A date long past is dropped.
        let past = with_date(&r, date(2027, 1, 1), Vec::new());
        r.ok(R::UpdateItem { item: past });
        let Some(Schedule::Weekly(w)) = r.d.state.item(id).map(|i| i.schedule.clone()) else {
            unreachable!()
        };
        assert_eq!(
            w.dates.keys().copied().collect::<Vec<_>>(),
            vec![date(2027, 1, 16)]
        );
        // Taking the Saturday back out while locked is a loosening.
        let mut back =
            r.d.state
                .item(id)
                .cloned()
                .unwrap_or_else(|| unreachable!());
        if let Schedule::Weekly(w) = &mut back.schedule {
            w.dates.clear();
        }
        assert_eq!(r.err(R::UpdateItem { item: back }), ErrorCode::Locked);
        // Sunday the 17th: outside the schedule, so the lock is open; the
        // Saturday is kept (its overnight ranges could reach into today).
        r.advance(2 * 86_400);
        let now = r.d.now();
        assert!(
            !r.d.state
                .item(id)
                .is_some_and(|i| i.is_locked(now, &TimeZone::UTC))
        );
        let dates = |r: &Rig| match r.d.state.item(id).map(|i| &i.schedule) {
            Some(Schedule::Weekly(w)) => w.dates.len(),
            _ => 99,
        };
        assert_eq!(dates(&r), 1);
        // Monday: housekeeping drops it.
        r.advance(86_400);
        assert_eq!(dates(&r), 0);
    }

    #[test]
    fn wake_autostart() {
        let mut r = Rig::new();
        let mut i = item("after sleep", &["x.com"]);
        i.enabled = false;
        i.autostart = vec![stillwater_core::item::Autostart::Wake { minutes: 30 }];
        let id = r.create(i);
        r.advance(1);
        r.advance(1);
        assert!(
            r.d.state.item(id).is_some_and(|i| !i.enabled),
            "no sleep yet"
        );
        r.advance(3600); // the daemon did not run for an hour: asleep
        assert!(
            r.d.state
                .item(id)
                .is_some_and(|i| i.enabled && i.ends_at.is_some())
        );
    }

    #[test]
    fn password_lock() {
        let mut r = Rig::new();
        let mut i = item("p", &["x.com"]);
        i.lock = Some(
            Lock::new(LockKind::Password {
                phc: String::new(),
                new_password: Some("short".into()),
            })
            .unwrap_or_else(|e| unreachable!("{e}")),
        );
        assert_eq!(
            r.err(R::CreateItem { item: i.clone() }),
            ErrorCode::BadRequest
        );
        if let Some(l) = &mut i.lock {
            l.kinds = vec![LockKind::Password {
                phc: String::new(),
                new_password: Some("hunter22".into()),
            }];
        }
        let id = r.create(i);
        let stored = r.d.state.item(id).and_then(|i| i.lock.clone());
        let Some(LockKind::Password { phc, new_password }) =
            stored.and_then(|l| l.kinds.into_iter().next())
        else {
            unreachable!()
        };
        assert!(phc.starts_with("$argon2") && new_password.is_none());
        assert!(
            !serde_json::to_string(&r.d.state)
                .unwrap_or_default()
                .contains("hunter22")
        );
        assert_eq!(r.err(R::DeleteItem { id }), ErrorCode::Locked);
        // Clients see a marker, never the hash; echoing it back keeps the lock.
        let Reply::Status(st) = r.ok(R::Status) else {
            unreachable!()
        };
        let shown = st
            .items
            .iter()
            .find(|v| v.item.id == id)
            .map(|v| v.item.clone());
        let Some(mut shown) = shown else {
            unreachable!()
        };
        assert!(
            !serde_json::to_string(&shown)
                .unwrap_or_default()
                .contains("argon2")
        );
        shown.reminders.push("breathe".into());
        r.ok(R::UpdateItem { item: shown });
        let target = LockTarget::Item(id);
        assert_eq!(
            r.err(R::Unlock {
                target,
                proof: Some(Proof::Password {
                    password: "wrong-one".into()
                }),
                proofs: None
            }),
            ErrorCode::WrongProof
        );
        r.advance(6);
        r.ok(R::Unlock {
            target,
            proof: Some(Proof::Password {
                password: "hunter22".into(),
            }),
            proofs: None,
        });
        r.ok(R::DeleteItem { id });
    }

    #[test]
    fn earned_breaks() {
        let mut r = Rig::new();
        let mut i = item("e", &["x.com"]);
        i.breaks = Some(stillwater_core::item::BreakRule {
            minutes: 5,
            per_day: 0,
            code_chars: 0,
            earn_every: 10,
        });
        let id = r.create(i);
        r.advance(1);
        assert_eq!(
            r.err(R::RequestBreak { id }),
            ErrorCode::BadRequest,
            "none earned yet"
        );
        for _ in 0..(10 * 60 / 5) {
            r.advance(5);
        }
        let Reply::BreakCode { left_today, .. } = r.ok(R::RequestBreak { id }) else {
            unreachable!()
        };
        assert_eq!(left_today, 1);
        r.ok(R::TakeBreak {
            id,
            code: String::new(),
        });
        assert_eq!(r.err(R::RequestBreak { id }), ErrorCode::BadRequest);
    }

    #[test]
    fn breaks_from_a_locked_block() {
        let mut r = Rig::new();
        let mut i = item("b", &["x.com"]);
        i.lock =
            Some(Lock::new(LockKind::Code { length: 8 }).unwrap_or_else(|e| unreachable!("{e}")));
        i.breaks = Some(stillwater_core::item::BreakRule {
            minutes: 5,
            per_day: 1,
            code_chars: 6,
            earn_every: 0,
        });
        let id = r.create(i);
        let Reply::BreakCode { code, left_today } = r.ok(R::RequestBreak { id }) else {
            unreachable!()
        };
        assert_eq!((code.len(), left_today), (6, 1));
        assert_eq!(
            r.err(R::TakeBreak {
                id,
                code: "wrong!".into()
            }),
            ErrorCode::BadRequest
        );
        r.d.handle_watch(FromWatch::BreakAsked { item: id });
        let Reply::Status(st) = r.ok(R::Status) else {
            unreachable!()
        };
        assert_eq!(st.break_asks.len(), 1);
        r.ok(R::TakeBreak { id, code });
        let Reply::Status(st) = r.ok(R::Status) else {
            unreachable!()
        };
        assert_eq!(st.break_asks.len(), 0);
        assert!(r.d.state.item(id).is_some_and(|i| i.paused_until.is_some()));
        assert_eq!(
            r.err(R::RequestBreak { id }),
            ErrorCode::BadRequest,
            "one a day"
        );
    }

    #[test]
    fn writer_done_ends_a_locked_writer_session() {
        let mut r = Rig::new();
        let mut i = item("Writer", &[]);
        i.kind = stillwater_core::item::ItemKind::Focus;
        i.lock =
            Some(Lock::new(LockKind::Code { length: 8 }).unwrap_or_else(|e| unreachable!("{e}")));
        let normal = r.create(i.clone());
        i.writer = true;
        let w = r.create(i);
        assert_eq!(r.err(R::DeleteItem { id: w }), ErrorCode::Locked);
        assert_eq!(r.err(R::WriterDone { id: normal }), ErrorCode::BadRequest);
        assert_eq!(
            r.err(R::WriterDone { id: w }),
            ErrorCode::Locked,
            "too soon"
        );
        r.advance(301);
        r.ok(R::WriterDone { id: w });
        assert!(r.d.state.item(w).is_none());
        assert!(r.d.state.item(normal).is_some());
    }

    #[test]
    fn tamper_tools_close_while_locked() {
        let mut r = Rig::new();
        if let Ok(mut p) = r.procs.0.lock() {
            p.procs.push(ProcInfo {
                pid: 700,
                uid: 1000,
                comm: "gnome-system-mo".into(),
                exe: Some("/usr/bin/gnome-system-monitor".into()),
                argv0: None,
                flatpak_id: None,
            });
        }
        let Reply::Settings { mut settings } = r.ok(R::GetSettings) else {
            unreachable!()
        };
        settings.block_tamper_tools = true;
        r.ok(R::UpdateSettings { settings });
        r.advance(1);
        let sigs = |r: &Rig| {
            r.procs
                .0
                .lock()
                .map(|p| p.signals.clone())
                .unwrap_or_default()
        };
        assert!(sigs(&r).is_empty(), "nothing is locked yet");
        let mut i = item("locked", &["x.com"]);
        i.lock =
            Some(Lock::new(LockKind::Code { length: 8 }).unwrap_or_else(|e| unreachable!("{e}")));
        r.create(i);
        r.advance(1);
        assert_eq!(sigs(&r), vec![(700, Signal::SIGTERM)]);
        let Reply::Settings { mut settings } = r.ok(R::GetSettings) else {
            unreachable!()
        };
        settings.block_tamper_tools = false;
        assert_eq!(r.err(R::UpdateSettings { settings }), ErrorCode::Locked);
    }

    #[test]
    fn pomodoro_waits_for_start() {
        let mut r = Rig::new();
        let start = r.d.now();
        let mut i = item("pomo", &["x.com"]);
        let c = stillwater_core::schedule::Cycle {
            start,
            work_minutes: 10,
            break_minutes: 5,
            rounds: 2,
            long_break_minutes: 0,
            long_every: 0,
            auto_start: false,
            started_rounds: 1,
        };
        let end = c.end();
        i.schedule = stillwater_core::Schedule::Cycle(c);
        i.ends_at = Some(end);
        i.lock =
            Some(Lock::new(LockKind::Until { at: end }).unwrap_or_else(|e| unreachable!("{e}")));
        let id = r.create(i);
        r.advance(1);
        assert!(r.get(id).status.is_blocking());
        r.advance(16 * 60);
        assert!(!r.get(id).status.is_blocking());
        assert_eq!(r.get(id).cycle.map(|c| c.phase), Some("waiting".into()));
        // Waiting a long time does not end the session.
        r.advance(30 * 60);
        assert_eq!(r.err(R::DeleteItem { id }), ErrorCode::Locked);
        r.ok(R::StartRound { id });
        r.advance(1);
        assert!(r.get(id).status.is_blocking());
        r.advance(10 * 60);
        assert!(matches!(r.get(id).status, ItemStatus::Finished));
    }

    #[test]
    fn autostart_turns_an_item_on() {
        let mut r = Rig::new();
        // The rig starts on Friday 2027-01-15 08:00 UTC.
        let mut i = item("morning", &["x.com"]);
        i.enabled = false;
        i.autostart = vec![stillwater_core::item::Autostart::Daily {
            time: 8 * 60 + 5,
            days: vec![4],
            minutes: 30,
        }];
        let id = r.create(i);
        r.advance(60);
        assert!(matches!(r.get(id).status, ItemStatus::Disabled));
        r.advance(4 * 60 + 1);
        assert!(r.get(id).status.is_blocking());
        assert!(r.get(id).item.ends_at.is_some());
        r.advance(31 * 60);
        assert!(matches!(r.get(id).status, ItemStatus::Finished));
    }

    #[test]
    fn weekday_autostart_survives_the_weekend_and_stays_locked() {
        let mut r = Rig::new();
        // The rig starts on Friday 2027-01-15 08:00 UTC.
        let mut i = item("workdays", &["x.com", "y.com"]);
        i.enabled = false;
        i.autostart = vec![stillwater_core::item::Autostart::Daily {
            time: 9 * 60,
            days: vec![0, 1, 2, 3, 4],
            minutes: 60,
        }];
        i.lock = Some(Lock {
            kinds: vec![LockKind::Code { length: 8 }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        let id = r.create(i);
        // A one-shot quick block next to it is still cleaned up.
        let mut q = item("quick", &["z.com"]);
        q.ends_at = r.now().checked_add(SignedDuration::from_mins(30)).ok();
        let quick = r.create(q);
        // Before the first run the lock already guards deletion.
        assert_eq!(r.err(R::DeleteItem { id }), ErrorCode::Locked);
        r.advance(60 * 60 + 1);
        assert!(r.get(id).status.is_blocking());
        // Saturday, a day after the run ended: still there, still locked.
        r.advance(25 * 3600);
        assert!(r.d.state.item(quick).is_none());
        let v = r.get(id);
        assert!(matches!(v.status, ItemStatus::Finished));
        assert!(v.locked);
        assert_eq!(r.err(R::DeleteItem { id }), ErrorCode::Locked);
        let mut fewer = v.item.clone();
        fewer.web.block.remove(&wp("y.com"));
        assert_eq!(r.err(R::UpdateItem { item: fewer }), ErrorCode::Locked);
        let mut no_autostart = v.item.clone();
        no_autostart.autostart.clear();
        assert_eq!(
            r.err(R::UpdateItem { item: no_autostart }),
            ErrorCode::Locked
        );
        // Tightening is still fine.
        let mut more = v.item;
        more.web.block.insert(wp("w.com"));
        r.ok(R::UpdateItem { item: more });
        // Monday 09:00: it starts again.
        r.advance(47 * 3600);
        assert!(r.get(id).status.is_blocking());
        assert!(r.hosts().contains("0.0.0.0 y.com"));
        // Once the code lock is opened, it can go.
        let t = LockTarget::Item(id);
        r.advance(3600);
        let Reply::Unlock(UnlockInfo::Code { code, .. }) = r.ok(R::RequestUnlock {
            target: t,
            steps: false,
        }) else {
            unreachable!()
        };
        r.ok(R::Unlock {
            target: t,
            proof: Some(Proof::Code { code }),
            proofs: None,
        });
        r.ok(R::DeleteItem { id });
    }

    #[test]
    fn pause_limit_and_delay() {
        let mut r = Rig::new();
        let id = r.create(item("p", &["x.com"]));
        let Reply::Settings { mut settings } = r.ok(R::GetSettings) else {
            unreachable!()
        };
        settings.pause_limit_per_day = 2;
        settings.pause_delay_secs = 60;
        r.ok(R::UpdateSettings { settings });
        r.ok(R::Pause { id, minutes: 5 });
        // Still blocking during the delay, paused after it.
        assert!(r.get(id).status.is_blocking());
        r.advance(61);
        assert!(matches!(r.get(id).status, ItemStatus::Paused { .. }));
        r.ok(R::Pause { id, minutes: 5 });
        assert_eq!(r.err(R::Pause { id, minutes: 5 }), ErrorCode::BadRequest);
    }

    #[test]
    fn cooldown_lock_flow() {
        let mut r = Rig::new();
        let mut i = item("cool", &["x.com"]);
        i.lock = Some(Lock {
            kinds: vec![LockKind::Cooldown {
                wait_secs: 600,
                relock_secs: 60,
            }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        let id = r.create(i);
        let t = LockTarget::Item(id);
        assert!(matches!(
            r.ok(R::RequestUnlock {
                target: t,
                steps: false,
            }),
            Reply::Unlock(UnlockInfo::Needs {
                needs: LockNeeds::Wait { .. }
            })
        ));
        r.advance(599);
        assert_eq!(r.err(R::DeleteItem { id }), ErrorCode::Locked);
        r.advance(1);
        r.ok(R::DeleteItem { id });
    }

    // ---- Combined locks (several kinds, all needed).

    #[allow(clippy::unnecessary_wraps)] // reads as `i.lock = combined(..)`
    #[test]
    fn bug_pass_1_fixes() {
        // A costly client-made password hash is refused (it would stall
        // the daemon each time it is checked).
        let mut r = Rig::new();
        let mut i = item("pw", &["x.com"]);
        i.lock = combined(vec![LockKind::Password {
            phc: "$argon2id$v=19$m=19456,t=40,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaA".into(),
            new_password: None,
        }]);
        assert_eq!(r.err(R::CreateItem { item: i }), ErrorCode::BadRequest);

        // A switched-off rule whose lock is closed can't be deleted.
        let mut i = item("off", &["x.com"]);
        i.lock = combined(vec![cooldown(3600)]);
        let id = r.create(i);
        let mut v = r.get(id).item;
        v.enabled = false;
        // Switching it off needs the lock open: do it the way a rule is
        // made off (created off) instead.
        let mut i = item("made off", &["x.com"]);
        i.enabled = false;
        i.lock = combined(vec![cooldown(3600)]);
        let off = r.create(i);
        assert_eq!(r.err(R::DeleteItem { id: off }), ErrorCode::Locked);
        let _ = v;

        // "Never while in force" stays once its until has passed.
        let mut i = item("hold", &["x.com"]);
        let mut l = Lock::new(LockKind::Until {
            at: r
                .now()
                .checked_add(SignedDuration::from_secs(60))
                .unwrap_or(r.now()),
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        l.hold_while_active = true;
        i.lock = Some(l);
        let hid = r.create(i);
        r.advance(120);
        let v = r.get(hid).item;
        r.ok(R::UpdateItem { item: v.clone() });
        assert!(r.get(hid).item.lock.is_some_and(|l| l.hold_while_active));
        let mut off = v;
        off.enabled = false;
        assert_eq!(r.err(R::UpdateItem { item: off }), ErrorCode::Locked);

        // Rotate -> daily on a locked rule is a loosening.
        let mut i = item("rot", &["x.com"]);
        i.allowance = stillwater_core::allowance::Allowance::Rotate {
            allowed_minutes: 1,
            blocked_minutes: 1380,
        };
        i.lock = combined(vec![cooldown(3600)]);
        let rid = r.create(i);
        let mut v = r.get(rid).item;
        v.allowance = stillwater_core::allowance::Allowance::Daily {
            minutes: 1,
            period: stillwater_core::allowance::Period::Day,
        };
        assert_eq!(r.err(R::UpdateItem { item: v }), ErrorCode::Locked);

        // Two of your lists can't share a name.
        let mut s = Settings::default();
        let list = |url: &str| stillwater_core::item::CustomList {
            name: "mine".into(),
            url: url.into(),
        };
        s.custom_lists.insert(list("https://a.example/list.txt"));
        s.custom_lists.insert(list("https://b.example/list.txt"));
        assert_eq!(
            r.err(R::UpdateSettings { settings: s }),
            ErrorCode::BadRequest
        );
    }

    #[test]
    fn protected_names_must_be_the_real_program() {
        let p = |comm: &str, exe: &str| ProcInfo {
            pid: 1234,
            uid: 1000,
            comm: comm.into(),
            exe: Some(exe.into()),
            argv0: None,
            flatpak_id: None,
        };
        assert!(is_protected(&p("sudo", "/usr/bin/sudo")));
        assert!(is_protected(&p("stillwater-ui", "/usr/bin/python3.12")));
        // A browser or game started through a link called "sudo".
        assert!(!is_protected(&p("sudo", "/usr/bin/sleep")));
        assert!(!is_protected(&p("sshd", "/home/u/.local/bin/sshd")));
        assert!(!is_protected(&p("brave", "/usr/bin/brave")));
    }

    #[allow(clippy::unnecessary_wraps)] // goes straight into `item.lock`
    fn combined(kinds: Vec<LockKind>) -> Option<Lock> {
        Some(Lock::with_kinds(kinds).unwrap_or_else(|e| unreachable!("{e}")))
    }

    fn steps_of(reply: Reply) -> (bool, bool, Vec<UnlockStep>) {
        let Reply::Unlock(UnlockInfo::Steps {
            open, held, steps, ..
        }) = reply
        else {
            unreachable!("not a steps reply: {reply:?}")
        };
        (open, held, steps)
    }

    fn friend_password(r: &mut Rig) -> String {
        let Reply::GeneratedPassword { password } = r.ok(R::GenerateFriendPassword {
            length: 32,
            current: None,
        }) else {
            unreachable!()
        };
        password
    }

    fn cooldown(wait_secs: u64) -> LockKind {
        LockKind::Cooldown {
            wait_secs,
            relock_secs: 3600,
        }
    }

    #[test]
    fn combined_lock_flow() {
        use stillwater_core::lock::StepNeeds;
        let mut r = Rig::new();
        let pw = friend_password(&mut r);
        let mut i = item("combo", &["x.com"]);
        i.lock = combined(vec![
            LockKind::Friend,
            cooldown(300),
            LockKind::Code { length: 8 },
        ]);
        let id = r.create(i);
        let t = LockTarget::Item(id);
        // A single proof (an older client) is one step, not the whole way.
        let (open, _, steps) = steps_of(r.ok(R::Unlock {
            target: t,
            proof: Some(Proof::Friend {
                password: pw.clone(),
            }),
            proofs: None,
        }));
        assert!(!open);
        assert!(steps[0].step.done);
        assert_eq!(steps[1].step.needs, Some(StepNeeds::Start));
        // Asking starts the cooldown and shows a fresh code.
        let (open, held, steps) = steps_of(r.ok(R::RequestUnlock {
            target: t,
            steps: false,
        }));
        assert!(!open && !held);
        assert_eq!(steps[1].step.needs, Some(StepNeeds::Wait));
        let code = steps[2].code.clone().unwrap_or_default();
        assert_eq!(code.len(), 8);
        // Proofs of a kind the lock doesn't have, or twice: refused.
        assert_eq!(
            r.err(R::Unlock {
                target: t,
                proof: Some(Proof::Password {
                    password: "x".into()
                }),
                proofs: None,
            }),
            ErrorCode::BadRequest
        );
        assert_eq!(
            r.err(R::Unlock {
                target: t,
                proof: Some(Proof::Friend {
                    password: pw.clone()
                }),
                proofs: Some(vec![Proof::Friend {
                    password: pw.clone()
                }]),
            }),
            ErrorCode::BadRequest
        );
        let (open, _, steps) = steps_of(r.ok(R::Unlock {
            target: t,
            proof: None,
            proofs: Some(vec![Proof::Code { code }]),
        }));
        assert!(!open);
        assert!(steps[0].step.done && steps[2].step.done && !steps[1].step.done);
        assert_eq!(r.err(R::DeleteItem { id }), ErrorCode::Locked);
        r.advance(300);
        // Every step done, but it opens when asked (the moment of opening).
        assert_eq!(r.err(R::DeleteItem { id }), ErrorCode::Locked);
        let (open, _, _) = steps_of(r.ok(R::Unlock {
            target: t,
            proof: None,
            proofs: Some(vec![]),
        }));
        assert!(open);
        r.ok(R::Pause { id, minutes: 10 });
        r.ok(R::Relock { target: t });
        assert_eq!(r.err(R::DeleteItem { id }), ErrorCode::Locked);

        // Proofs run out after 10 minutes.
        r.ok(R::RequestUnlock {
            target: t,
            steps: true,
        });
        r.ok(R::Unlock {
            target: t,
            proof: Some(Proof::Friend {
                password: pw.clone(),
            }),
            proofs: None,
        });
        r.advance(stillwater_core::lock::STEP_WINDOW_SECS);
        let (open, _, steps) = steps_of(r.ok(R::RequestUnlock {
            target: t,
            steps: false,
        }));
        assert!(!open);
        assert_eq!(steps[0].step.needs, Some(StepNeeds::Proof));
        assert!(steps[1].step.done);
    }

    #[test]
    fn combined_lock_strictness_and_master_key() {
        let mut r = Rig::new();
        let pw = friend_password(&mut r);
        let mut i = item("combo", &["x.com"]);
        i.lock = combined(vec![LockKind::Code { length: 8 }, LockKind::Restart]);
        let id = r.create(i);
        let t = LockTarget::Item(id);
        // Adding a kind while locked is fine; removing or weakening one is not.
        let mut v = r.get(id).item;
        v.lock = combined(vec![
            LockKind::Code { length: 16 },
            LockKind::Restart,
            cooldown(60),
        ]);
        r.ok(R::UpdateItem { item: v.clone() });
        let mut w = v.clone();
        w.lock = combined(vec![LockKind::Code { length: 16 }, LockKind::Restart]);
        assert_eq!(r.err(R::UpdateItem { item: w }), ErrorCode::Locked);
        let mut w = v.clone();
        w.lock = combined(vec![
            LockKind::Code { length: 8 },
            LockKind::Restart,
            cooldown(60),
        ]);
        assert_eq!(r.err(R::UpdateItem { item: w }), ErrorCode::Locked);
        // The friend password opens it only as a master key.
        assert_eq!(
            r.err(R::Unlock {
                target: t,
                proof: Some(Proof::Friend {
                    password: pw.clone()
                }),
                proofs: None,
            }),
            ErrorCode::BadRequest
        );
        // Turning the master key on while a lock is closed would be a way
        // out of it: refused.
        let master = Settings {
            friend_is_master: true,
            ..Settings::default()
        };
        assert_eq!(
            r.err(R::UpdateSettings {
                settings: master.clone()
            }),
            ErrorCode::Locked
        );
        // Turned on before, it opens a combined lock on its own.
        let mut r = Rig::new();
        let pw = friend_password(&mut r);
        r.ok(R::UpdateSettings { settings: master });
        let mut i = item("combo", &["x.com"]);
        i.lock = combined(vec![LockKind::Code { length: 8 }, LockKind::Restart]);
        let id = r.create(i);
        let (open, _, _) = steps_of(r.ok(R::Unlock {
            target: LockTarget::Item(id),
            proof: Some(Proof::Friend { password: pw }),
            proofs: None,
        }));
        assert!(open);
        r.ok(R::DeleteItem { id });
    }

    #[test]
    fn combined_lock_with_friend_guards_the_friend_password() {
        let mut r = Rig::new();
        friend_password(&mut r);
        let mut i = item("combo", &["x.com"]);
        i.lock = combined(vec![LockKind::Restart, LockKind::Friend]);
        r.create(i);
        assert_eq!(
            r.err(R::GenerateFriendPassword {
                length: 32,
                current: None
            }),
            ErrorCode::Locked
        );
        // No friend password yet, and a closed combined lock with a friend
        // step: setting a first one is refused.
        let mut r = Rig::new();
        let mut i = item("combo", &["x.com"]);
        i.lock = combined(vec![LockKind::Code { length: 8 }, LockKind::Friend]);
        r.create(i);
        assert_eq!(
            r.err(R::GenerateFriendPassword {
                length: 32,
                current: None
            }),
            ErrorCode::Locked
        );
    }

    #[test]
    fn combined_lock_held_while_in_force() {
        let mut r = Rig::new();
        let pw = friend_password(&mut r);
        let mut i = item("held", &["x.com"]);
        let mut l = combined(vec![LockKind::Friend, LockKind::Code { length: 8 }]);
        if let Some(l) = &mut l {
            l.hold_while_active = true;
        }
        i.lock = l;
        let id = r.create(i);
        let t = LockTarget::Item(id);
        let (open, held, steps) = steps_of(r.ok(R::RequestUnlock {
            target: t,
            steps: false,
        }));
        assert!(!open && held);
        assert!(steps.iter().all(|s| s.code.is_none()));
        assert_eq!(
            r.err(R::Unlock {
                target: t,
                proof: Some(Proof::Friend { password: pw }),
                proofs: None,
            }),
            ErrorCode::Locked
        );
        // An outside-schedule step works the same way.
        let mut j = item("outside", &["y.com"]);
        j.lock = combined(vec![LockKind::OutsideSchedule, LockKind::Restart]);
        let jd = r.create(j);
        let (_, held, _) = steps_of(r.ok(R::RequestUnlock {
            target: LockTarget::Item(jd),
            steps: true,
        }));
        assert!(held);
        assert_eq!(r.err(R::DeleteItem { id: jd }), ErrorCode::Locked);
    }

    #[test]
    fn combined_lock_password_and_old_json() {
        let mut r = Rig::new();
        // An older client sends `kind`.
        let mut v = serde_json::to_value(item("old", &["x.com"])).unwrap_or_default();
        v["lock"] = serde_json::json!({"kind":{"type":"code","length":8}});
        let old: BlockItem = serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"));
        let id = r.create(old);
        let shown = serde_json::to_value(r.get(id).item.lock).unwrap_or_default();
        assert_eq!(shown["kind"]["type"], "code");
        assert_eq!(shown["kinds"][0]["type"], "code");

        // A password kind in a combination is hashed, and hidden.
        let mut i = item("pw", &["y.com"]);
        i.lock = combined(vec![
            LockKind::Password {
                phc: String::new(),
                new_password: Some("hunter22".into()),
            },
            LockKind::Restart,
        ]);
        let id = r.create(i);
        assert!(
            !serde_json::to_string(&r.d.state)
                .unwrap_or_default()
                .contains("hunter22")
        );
        let view = r.get(id).item;
        let shown = serde_json::to_value(&view.lock).unwrap_or_default();
        assert_eq!(shown["kinds"][0]["phc"], HIDDEN_PHC);
        assert_eq!(shown["kind"]["phc"], HIDDEN_PHC);
        // Echoed back unchanged: the same lock (not a loosening).
        r.ok(R::UpdateItem { item: view });
        let t = LockTarget::Item(id);
        assert_eq!(
            r.err(R::Unlock {
                target: t,
                proof: Some(Proof::Password {
                    password: "wrong-one".into()
                }),
                proofs: None,
            }),
            ErrorCode::WrongProof
        );
        r.d.password_wait = None;
        let (open, _, steps) = steps_of(r.ok(R::Unlock {
            target: t,
            proof: Some(Proof::Password {
                password: "hunter22".into(),
            }),
            proofs: None,
        }));
        assert!(!open && steps[0].step.done && !steps[1].step.done);
    }

    #[test]
    fn friend_lock_and_password_rules() {
        let mut r = Rig::new();
        assert_eq!(
            r.err(R::SetFriendPassword {
                password: "sixteen-chars-xx".into(),
                current: None
            }),
            ErrorCode::BadRequest
        );
        let Reply::GeneratedPassword { password } = r.ok(R::GenerateFriendPassword {
            length: 64,
            current: None,
        }) else {
            unreachable!()
        };
        assert_eq!(password.len(), 64);
        let mut i = item("friend", &["x.com"]);
        i.lock = Some(Lock {
            kinds: vec![LockKind::Friend],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        let id = r.create(i);
        // In use: cannot be replaced without the current password.
        assert_eq!(
            r.err(R::GenerateFriendPassword {
                length: 32,
                current: None
            }),
            ErrorCode::Locked
        );
        let t = LockTarget::Item(id);
        assert_eq!(
            r.err(R::Unlock {
                target: t,
                proof: Some(Proof::Friend {
                    password: "wrong".into()
                }),
                proofs: None
            }),
            ErrorCode::WrongProof
        );
        r.ok(R::Unlock {
            target: t,
            proof: Some(Proof::Friend {
                password: password.clone(),
            }),
            proofs: None,
        });
        r.ok(R::DeleteItem { id });
        // The friend password does not open other lock kinds unless it is a master key.
        let mut j = item("until", &["y.com"]);
        j.lock = Some(Lock {
            kinds: vec![LockKind::Until {
                at: r
                    .now()
                    .checked_add(SignedDuration::from_hours(5))
                    .unwrap_or(r.now()),
            }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        let jd = r.create(j);
        let tj = LockTarget::Item(jd);
        assert_eq!(
            r.err(R::Unlock {
                target: tj,
                proof: Some(Proof::Friend {
                    password: password.clone()
                }),
                proofs: None
            }),
            ErrorCode::BadRequest
        );
        // The master key can't be turned on while this lock is closed.
        let s = Settings {
            friend_is_master: true,
            ..Settings::default()
        };
        assert_eq!(r.err(R::UpdateSettings { settings: s }), ErrorCode::Locked);
        let _ = (password, jd, tj);
    }

    #[test]
    fn friend_password_cannot_be_replaced_to_end_device_or_nuclear() {
        let mut r = Rig::new();
        let root = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        r.d.backends.sysconf = Some(crate::sysconfig::SystemConfig::new(
            root.path().to_owned(),
            Box::new(stillwater_sys::sysconf::FakeRunner::default()),
        ));
        let later = r
            .now()
            .checked_add(SignedDuration::from_hours(2))
            .unwrap_or(r.now());
        let device = crate::device::DeviceBlock {
            action: crate::device::DeviceAction::LockScreen,
            started: r.now(),
            until: later,
        };
        let new_pw = || "a-brand-new-friend-password".to_owned();
        // No friend password yet: setting one during a device block would
        // be a way to end it.
        r.d.runtime.device = Some(device.clone());
        assert_eq!(
            r.err(R::SetFriendPassword {
                password: new_pw(),
                current: None
            }),
            ErrorCode::Locked
        );
        r.d.runtime.device = None;
        let Reply::GeneratedPassword { password } = r.ok(R::GenerateFriendPassword {
            length: 32,
            current: None,
        }) else {
            unreachable!()
        };

        // A device block runs (from a text console, say): the password
        // can't be replaced without the current one, so the new one does
        // not release it.
        r.d.runtime.device = Some(device);
        assert_eq!(
            r.err(R::SetFriendPassword {
                password: new_pw(),
                current: None
            }),
            ErrorCode::Locked
        );
        assert_eq!(
            r.err(R::GenerateFriendPassword {
                length: 32,
                current: None
            }),
            ErrorCode::Locked
        );
        assert_eq!(
            r.err(R::SetFriendPassword {
                password: new_pw(),
                current: Some("not-the-friend-password".into())
            }),
            ErrorCode::WrongProof
        );
        assert_eq!(
            r.err(R::DeviceRelease { password: new_pw() }),
            ErrorCode::WrongProof
        );
        r.ok(R::DeviceRelease {
            password: password.clone(),
        });

        // Nuclear mode: the same.
        if let Some(sc) = &r.d.backends.sysconf {
            crate::nuclear::set_until(&sc.files, Some(later))
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        assert_eq!(
            r.err(R::SetFriendPassword {
                password: new_pw(),
                current: None
            }),
            ErrorCode::Locked
        );
        assert_eq!(
            r.err(R::NuclearRelease { password: new_pw() }),
            ErrorCode::WrongProof
        );
        // Knowing the current password, it may be changed.
        r.ok(R::SetFriendPassword {
            password: new_pw(),
            current: Some(password),
        });
        r.ok(R::NuclearRelease { password: new_pw() });
    }

    #[test]
    fn versions() {
        assert!(version_older("0.1.4", "0.2.5"));
        assert!(version_older("0.2", "0.2.1"));
        assert!(!version_older("0.2.10", "0.2.5"));
        assert!(!version_older("0.2.5", "0.2.5"));
    }

    #[test]
    fn apps_behind_a_prompt_are_held_then_resumed_or_closed() {
        let mut r = Rig::new();
        let discord = |pid| ProcInfo {
            pid,
            uid: 1000,
            comm: "Discord".into(),
            exe: Some("/app/discord/Discord".into()),
            argv0: None,
            flatpak_id: Some("com.discordapp.Discord".into()),
        };
        if let Ok(mut p) = r.procs.0.lock() {
            p.procs.push(discord(500));
        }
        let mut i = item("chat", &[]);
        i.apps.insert(
            AppPattern::parse("flatpak:com.discordapp.Discord").unwrap_or(AppPattern::Steam),
        );
        i.allowance = stillwater_core::allowance::Allowance::Daily {
            minutes: 60,
            period: stillwater_core::allowance::Period::Day,
        };
        i.prompt = Some(stillwater_core::item::Prompt {
            wait_secs: 5,
            ask_intent: false,
            max_minutes: 10,
            per_day: 0,
            cooldown_secs: 0,
        });
        let id = r.create(i);
        r.advance(1);
        let signals = |r: &Rig| {
            r.procs
                .0
                .lock()
                .map(|p| p.signals.clone())
                .unwrap_or_default()
        };
        assert_eq!(signals(&r), vec![(500, Signal::SIGSTOP)]);
        let Reply::Status(st) = r.ok(R::Status) else {
            unreachable!()
        };
        assert_eq!(st.app_prompts.len(), 1);
        assert_eq!(st.app_prompts[0].app, "Discord");
        // The tray picks it up, waits, answers: the app runs again.
        r.ok(R::OpenPrompt { id });
        r.advance(6);
        r.ok(R::StartSession {
            id,
            minutes: 5,
            intent: String::new(),
        });
        r.advance(1);
        assert_eq!(signals(&r).last(), Some(&(500, Signal::SIGCONT)));
        let Reply::Status(st) = r.ok(R::Status) else {
            unreachable!()
        };
        assert_eq!(st.app_prompts, vec![]);

        // Nobody answers: closed after a few seconds.
        r.ok(R::EndSession { id });
        if let Ok(mut p) = r.procs.0.lock() {
            p.signals.clear();
        }
        r.advance(1);
        assert_eq!(signals(&r), vec![(500, Signal::SIGSTOP)]);
        r.advance(HOLD_ACK_SECS + 2);
        assert!(signals(&r).contains(&(500, Signal::SIGTERM)));
    }

    #[test]
    fn a_terminal_program_keeps_running_by_default() {
        let mut r = Rig::new();
        if let Ok(mut p) = r.procs.0.lock() {
            p.procs.push(ProcInfo {
                pid: 700,
                uid: 1000,
                comm: "codex".into(),
                exe: Some("/home/u/.local/bin/codex".into()),
                argv0: Some("codex".into()),
                flatpak_id: None,
            });
            p.ttys.insert(700, 34817);
        }
        // Blocked: left running (the watcher hides its window).
        let mut i = item("ai", &[]);
        i.apps
            .insert(AppPattern::parse("exe:codex").unwrap_or(AppPattern::Steam));
        let id = r.create(i);
        r.advance(2);
        let signals = r
            .procs
            .0
            .lock()
            .map(|p| p.signals.clone())
            .unwrap_or_default();
        assert!(signals.is_empty(), "{signals:?}");
        // Behind a prompt: still running, and asked about.
        let mut v = r.get(id).item;
        v.allowance = stillwater_core::allowance::Allowance::Unlimited;
        v.prompt = Some(stillwater_core::item::Prompt {
            wait_secs: 10,
            ask_intent: false,
            max_minutes: 10,
            per_day: 0,
            cooldown_secs: 0,
        });
        r.ok(R::UpdateItem { item: v });
        r.advance(1);
        let signals = r
            .procs
            .0
            .lock()
            .map(|p| p.signals.clone())
            .unwrap_or_default();
        assert!(signals.is_empty(), "{signals:?}");
        let Reply::Status(st) = r.ok(R::Status) else {
            unreachable!()
        };
        assert_eq!(st.app_prompts.len(), 1);
        assert!(st.app_prompts[0].terminal && !st.app_prompts[0].closed);
    }

    #[test]
    fn a_terminal_program_is_closed_and_asked_about() {
        let mut r = Rig::new();
        if let Ok(mut p) = r.procs.0.lock() {
            p.procs.push(ProcInfo {
                pid: 600,
                uid: 1000,
                comm: "claude".into(),
                exe: Some("/home/u/.local/share/claude/versions/2.1".into()),
                argv0: Some("claude".into()),
                flatpak_id: None,
            });
            p.ttys.insert(600, 34816);
        }
        let mut i = item("ai", &[]);
        i.apps
            .insert(AppPattern::parse("exe:claude").unwrap_or(AppPattern::Steam));
        i.close_terminal_programs = true;
        i.allowance = stillwater_core::allowance::Allowance::Unlimited;
        i.prompt = Some(stillwater_core::item::Prompt {
            wait_secs: 30,
            ask_intent: false,
            max_minutes: 10,
            per_day: 0,
            cooldown_secs: 0,
        });
        let id = r.create(i);
        r.advance(1);
        let signals = r
            .procs
            .0
            .lock()
            .map(|p| p.signals.clone())
            .unwrap_or_default();
        assert!(
            signals
                .iter()
                .any(|(pid, s)| *pid == 600 && *s == Signal::SIGTERM)
        );
        assert!(!signals.iter().any(|(_, s)| *s == Signal::SIGSTOP));
        let Reply::Status(st) = r.ok(R::Status) else {
            unreachable!()
        };
        assert_eq!(st.app_prompts.len(), 1);
        assert!(st.app_prompts[0].closed && st.app_prompts[0].item == id);
        // Answered: the question goes away; started again, it runs.
        r.advance(30);
        r.ok(R::StartSession {
            id,
            minutes: 5,
            intent: String::new(),
        });
        r.advance(1);
        let Reply::Status(st) = r.ok(R::Status) else {
            unreachable!()
        };
        assert_eq!(st.app_prompts.len(), 0);
    }

    #[test]
    fn held_app_continued_by_hand_is_paused_again_then_closed() {
        let mut r = Rig::new();
        let proc_ = |pid, comm: &str| ProcInfo {
            pid,
            uid: 1000,
            comm: comm.into(),
            exe: Some(format!("/usr/bin/{comm}")),
            argv0: None,
            flatpak_id: None,
        };
        if let Ok(mut p) = r.procs.0.lock() {
            p.procs.push(proc_(500, "discord"));
            p.start_times.insert(500, 111);
        }
        let mut i = item("chat", &[]);
        i.apps
            .insert(AppPattern::parse("exe:discord").unwrap_or(AppPattern::Steam));
        i.allowance = stillwater_core::allowance::Allowance::Daily {
            minutes: 60,
            period: stillwater_core::allowance::Period::Day,
        };
        i.prompt = Some(stillwater_core::item::Prompt {
            wait_secs: 60,
            ask_intent: false,
            max_minutes: 10,
            per_day: 0,
            cooldown_secs: 0,
        });
        let id = r.create(i);
        let signals = |r: &Rig| {
            r.procs
                .0
                .lock()
                .map(|p| p.signals.clone())
                .unwrap_or_default()
        };
        let clear = |r: &Rig| {
            if let Ok(mut p) = r.procs.0.lock() {
                p.signals.clear();
            }
        };
        let cont_by_hand = |r: &Rig, pid| {
            if let Ok(mut p) = r.procs.0.lock() {
                p.stopped.remove(&pid);
            }
        };
        let held = |r: &mut Rig| {
            let Reply::Status(st) = r.ok(R::Status) else {
                unreachable!()
            };
            st.app_prompts.len()
        };
        r.advance(1);
        r.ok(R::OpenPrompt { id });
        assert_eq!(signals(&r), vec![(500, Signal::SIGSTOP)]);
        clear(&r);
        // Still paused: left alone.
        r.advance(1);
        assert_eq!(signals(&r), vec![]);
        // `kill -CONT 500` from a terminal: paused again on the next tick.
        cont_by_hand(&r, 500);
        r.advance(1);
        assert_eq!(signals(&r), vec![(500, Signal::SIGSTOP)]);
        assert_eq!(held(&mut r), 1);
        clear(&r);
        // Again: now it is closed, without a session or any allowance used.
        cont_by_hand(&r, 500);
        r.advance(1);
        assert!(signals(&r).contains(&(500, Signal::SIGTERM)));
        assert_eq!(held(&mut r), 0);
        assert_eq!(r.get(id).used_secs, 0);

        // A held pid that exits and is reused by another program is not
        // signalled (the start time differs) and is no longer held.
        if let Ok(mut p) = r.procs.0.lock() {
            p.procs.push(proc_(600, "discord"));
            p.start_times.insert(600, 222);
        }
        r.advance(1);
        assert_eq!(held(&mut r), 1);
        clear(&r);
        if let Ok(mut p) = r.procs.0.lock() {
            p.procs.retain(|q| q.pid != 600);
            p.stopped.remove(&600);
            p.procs.push(proc_(600, "bash"));
            p.start_times.insert(600, 333);
        }
        r.advance(1);
        assert_eq!(signals(&r), vec![]);
        assert_eq!(held(&mut r), 0);
    }

    #[test]
    fn blocked_app_is_terminated_then_killed() {
        let mut r = Rig::new();
        if let Ok(mut p) = r.procs.0.lock() {
            p.procs.push(ProcInfo {
                pid: 500,
                uid: 1000,
                comm: "Discord".into(),
                exe: Some("/app/discord/Discord".into()),
                argv0: None,
                flatpak_id: Some("com.discordapp.Discord".into()),
            });
            p.procs.push(ProcInfo {
                pid: 501,
                uid: 0,
                comm: "Discord".into(),
                exe: None,
                argv0: None,
                flatpak_id: Some("com.discordapp.Discord".into()),
            });
            p.procs.push(ProcInfo {
                pid: 502,
                uid: 1000,
                comm: "bash".into(),
                exe: Some("/usr/bin/bash".into()),
                argv0: None,
                flatpak_id: None,
            });
        }
        let mut i = item("apps", &[]);
        i.apps.insert(
            AppPattern::parse("flatpak:com.discordapp.Discord").unwrap_or(AppPattern::Steam),
        );
        r.create(i);
        r.advance(1);
        let signals = r
            .procs
            .0
            .lock()
            .map(|p| p.signals.clone())
            .unwrap_or_default();
        assert_eq!(
            signals,
            vec![(500, Signal::SIGTERM)],
            "root-owned and unrelated processes are left alone"
        );
    }

    #[test]
    fn emergency_stop_respects_locks() {
        let mut r = Rig::new();
        let mut i = item("locked", &["x.com"]);
        i.lock = Some(Lock {
            kinds: vec![LockKind::Until {
                at: r
                    .now()
                    .checked_add(SignedDuration::from_hours(1))
                    .unwrap_or(r.now()),
            }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        r.create(i);
        r.create(item("free", &["y.com"]));
        assert_eq!(r.err(R::EmergencyStop { proof: None }), ErrorCode::Locked);
        assert!(matches!(
            r.ok(R::CanUninstall),
            Reply::CanUninstall { allowed: false, .. }
        ));
        r.advance(3601);
        r.ok(R::EmergencyStop { proof: None });
        assert!(matches!(
            r.ok(R::CanUninstall),
            Reply::CanUninstall { allowed: true, .. }
        ));
    }

    #[test]
    fn protection_lock_guards_settings() {
        let mut r = Rig::new();
        let s = Settings {
            extension_enforcement: true,
            protection_lock: Some(Lock {
                kinds: vec![LockKind::Code { length: 8 }],
                state: stillwater_core::LockState::default(),
                hold_while_active: false,
            }),
            ..Settings::default()
        };
        r.ok(R::UpdateSettings {
            settings: s.clone(),
        });
        let mut looser = s.clone();
        looser.extension_enforcement = false;
        assert_eq!(
            r.err(R::UpdateSettings { settings: looser }),
            ErrorCode::Locked
        );
        let mut tighter = s;
        tighter.safe_search = true;
        r.ok(R::UpdateSettings { settings: tighter });
    }

    #[test]
    fn a_locked_blocks_own_list_cannot_be_removed_or_repointed() {
        use stillwater_core::item::CustomList;
        let mut r = Rig::new();
        let mine = CustomList {
            name: "mine".into(),
            url: "https://lists.example/mine".into(),
        };
        // No settings lock at all: only the block's own lock guards it.
        let mut s = Settings::default();
        s.custom_lists.insert(mine.clone());
        r.ok(R::UpdateSettings {
            settings: s.clone(),
        });
        let mut i = item("own list", &[]);
        i.web.presets.insert("custom-mine".into());
        i.lock = Some(Lock {
            kinds: vec![LockKind::Code { length: 8 }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        let id = r.create(i);

        let with = |lists: &[CustomList]| Settings {
            custom_lists: lists.iter().cloned().collect(),
            ..s.clone()
        };
        let elsewhere = CustomList {
            url: "https://lists.example/empty".into(),
            ..mine.clone()
        };
        let renamed = CustomList {
            name: "other".into(),
            ..mine.clone()
        };
        for settings in [with(&[]), with(&[elsewhere]), with(&[renamed])] {
            assert_eq!(r.err(R::UpdateSettings { settings }), ErrorCode::Locked);
        }
        assert!(r.d.state.settings.custom_lists.contains(&mine));
        // Adding another list is fine.
        let extra = CustomList {
            name: "more".into(),
            url: "https://lists.example/more".into(),
        };
        r.ok(R::UpdateSettings {
            settings: with(&[mine.clone(), extra.clone()]),
        });

        // With the block's lock open, the list may go.
        let t = LockTarget::Item(id);
        let Reply::Unlock(UnlockInfo::Code { code, .. }) = r.ok(R::RequestUnlock {
            target: t,
            steps: false,
        }) else {
            unreachable!()
        };
        r.ok(R::Unlock {
            target: t,
            proof: Some(Proof::Code { code }),
            proofs: None,
        });
        r.ok(R::UpdateSettings {
            settings: with(&[extra]),
        });
    }

    #[test]
    fn state_survives_restart() {
        let mut r = Rig::new();
        let id = r.create(item("persist", &["x.com"]));
        let dir = r.d.store.dir.clone();
        let reloaded = Store { dir }.load_state().unwrap_or_default();
        assert!(reloaded.item(id).is_some());
    }

    /// (replace key, title) of each notification.
    type NoteLog = Arc<Mutex<Vec<(Option<String>, String)>>>;

    #[derive(Clone, Default)]
    struct Notes(NoteLog);
    impl stillwater_sys::notify::Notifier for Notes {
        fn notify(&mut self, title: &str, _body: &str, _critical: bool) {
            if let Ok(mut v) = self.0.lock() {
                v.push((None, title.to_owned()));
            }
        }
        fn notify_replacing(&mut self, key: &str, title: &str, _body: &str, _critical: bool) {
            if let Ok(mut v) = self.0.lock() {
                v.push((Some(key.to_owned()), title.to_owned()));
            }
        }
    }

    #[test]
    fn incognito_reminder_then_thanks() {
        let mut r = Rig::new();
        let notes = Notes::default();
        r.d.backends.notifier = Box::new(notes.clone());
        let report = |allowed| ExtensionReport {
            browser: "brave".into(),
            pid: Some(1),
            version: "0.1".into(),
            incognito_allowed: allowed,
            install_type: "admin".into(),
            seconds_since_seen: 0,
        };
        r.d.handle_watch(FromWatch::Extensions {
            list: vec![report(false)],
        });
        r.d.handle_watch(FromWatch::Extensions {
            list: vec![report(false)],
        });
        r.d.handle_watch(FromWatch::Extensions {
            list: vec![report(true)],
        });
        r.d.handle_watch(FromWatch::Extensions {
            list: vec![report(true)],
        });
        let got = notes.0.lock().map(|v| v.clone()).unwrap_or_default();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got.iter()
                .all(|(k, _)| k.as_deref() == Some(INCOGNITO_NOTE))
        );
        assert!(got[0].1.contains("Allow Stillwater in Brave"));
        assert!(got[1].1.contains("has been allowed in incognito"));

        // Private windows off: no reminders.
        let s = Settings {
            private_windows: stillwater_core::item::PrivateWindows::Disabled,
            ..Settings::default()
        };
        r.ok(R::UpdateSettings { settings: s });
        r.d.handle_watch(FromWatch::Extensions {
            list: vec![report(false)],
        });
        assert_eq!(notes.0.lock().map_or(0, |v| v.len()), 2);
    }

    /// The daemon stops and starts again on the same state directory.
    fn restart(r: &mut Rig) {
        let backends = Backends {
            hosts: Box::new(r.hosts.clone()),
            procs: Box::new(r.procs.clone()),
            clock: Box::new(r.clock.clone()),
            notifier: Box::new(stillwater_sys::notify::LogNotifier::default()),
            sysconf: None,
            net: Box::new(stillwater_sys::netid::FakeNetwork::default()),
        };
        r.d.save_runtime(r.now());
        let store = r.d.store.clone();
        r.d = Daemon::new(store, PresetLibrary::new(), 1000, backends)
            .unwrap_or_else(|e| unreachable!("{e}"));
        r.d.tz = TimeZone::UTC;
    }

    #[test]
    fn reentry_wait_holds_across_a_restart() {
        use stillwater_core::allowance::{Allowance, Period};
        use stillwater_core::item::{Reentry, ReentryReset};
        let mut r = Rig::new();
        let mut i = item("yt", &["youtube.com"]);
        i.allowance = Allowance::Daily {
            minutes: 60,
            period: Period::Day,
        };
        i.reentry = Some(Reentry {
            wait_secs: 600,
            add_secs: 300,
            reset: ReentryReset::Day,
        });
        let id = r.create(i);
        r.d.tick();
        let used = |r: &mut Rig, secs: u64| {
            r.d.handle_watch(FromWatch::Usage {
                items: vec![(id, secs)],
            });
        };
        // 30 seconds of use, then the daemon restarts before the stretch
        // is over (the last use was saved at once).
        used(&mut r, 5);
        r.advance(5);
        used(&mut r, 5);
        let last = r.now();
        // Nothing saved this but the use itself.
        let runtime = Store {
            dir: r.d.store.dir.clone(),
        }
        .load_runtime();
        assert_eq!(
            runtime
                .usage
                .reentry
                .get(&id)
                .and_then(|s| s.open)
                .map(|o| o.1),
            Some(last)
        );
        restart(&mut r);
        r.advance(30);
        assert!(matches!(r.get(id).status, ItemStatus::Allowed { .. }));
        r.advance(30);
        let until = last
            .checked_add(SignedDuration::from_secs(600))
            .unwrap_or(last);
        let v = r.get(id);
        assert_eq!(v.status, ItemStatus::Blocking { until: Some(until) });
        assert!(r.hosts().contains("youtube.com"));
        let info = v.reentry.unwrap_or_else(|| unreachable!());
        assert_eq!(info.entries_today, 1);
        assert_eq!(info.next_wait_secs, 900);
        assert_eq!(info.blocked_until, Some(until));
        // The block page says why and until when.
        let snap = r.d.reentry_holds(&r.d.evaluation(r.now()), r.now());
        assert_eq!(snap.get(&id), Some(&until));
        // Another restart while waiting: still waiting, same end.
        restart(&mut r);
        r.advance(60);
        assert_eq!(
            r.get(id).status,
            ItemStatus::Blocking { until: Some(until) }
        );
        // Wait over: allowed; the view JSON carries the figures.
        r.advance(600);
        let v = r.get(id);
        assert!(matches!(v.status, ItemStatus::Allowed { .. }));
        let j = serde_json::to_value(&v).unwrap_or_default();
        assert_eq!(
            j["reentry"],
            serde_json::json!({"entries_today":1,"next_wait_secs":900,"entry_open":false})
        );
        // Removing the wait is a loosening: refused while locked.
        let mut locked_item = r.get(id).item;
        locked_item.lock =
            Some(Lock::new(LockKind::Code { length: 8 }).unwrap_or_else(|e| unreachable!("{e}")));
        r.ok(R::UpdateItem {
            item: locked_item.clone(),
        });
        let mut looser = r.get(id).item;
        looser.reentry = None;
        assert_eq!(r.err(R::UpdateItem { item: looser }), ErrorCode::Locked);
        let mut tighter = r.get(id).item;
        tighter.reentry = tighter.reentry.map(|x| Reentry {
            wait_secs: 1200,
            ..x
        });
        r.ok(R::UpdateItem { item: tighter });
        // Without an allowance it is refused.
        let mut flat = item("flat", &["x.com"]);
        flat.reentry = Some(Reentry {
            wait_secs: 60,
            add_secs: 0,
            reset: ReentryReset::Day,
        });
        assert_eq!(r.err(R::CreateItem { item: flat }), ErrorCode::BadRequest);
    }

    #[test]
    fn switched_off_rule_turns_back_on_at_midnight() {
        use stillwater_core::item::{Autostart, Reenable};
        let mut r = Rig::new();
        let notes = Notes::default();
        r.d.backends.notifier = Box::new(notes.clone());
        let mut i = item("news", &["news.example"]);
        i.reenable = Some(Reenable {
            days: vec![6, 5, 4, 3, 2, 1, 0, 0],
            times: vec![0],
        });
        let id = r.create(i);
        // Stored sorted, without repeats.
        assert_eq!(
            r.get(id).item.reenable.map(|x| x.days),
            Some(vec![0, 1, 2, 3, 4, 5, 6])
        );
        r.d.tick();
        assert!(r.hosts().contains("news.example"));
        // Switched off at 08:00 on Friday 2027-01-15.
        let mut off = r.get(id).item;
        off.enabled = false;
        r.ok(R::UpdateItem { item: off });
        r.advance(1);
        assert_eq!(r.get(id).status, ItemStatus::Disabled);
        assert!(!r.hosts().contains("news.example"));
        // Still off just before midnight; on right after it.
        r.advance(16 * 3600 - 2);
        assert!(!r.get(id).item.enabled);
        r.advance(1);
        assert!(r.get(id).item.enabled);
        assert!(r.hosts().contains("news.example"));
        assert!(
            notes
                .0
                .lock()
                .is_ok_and(|v| v.iter().any(|(_, t)| t == "Rule turned back on"))
        );
        // Switched off again; the computer sleeps through the next
        // midnight (and a restart): on at the first tick after waking.
        let mut off = r.get(id).item;
        off.enabled = false;
        r.ok(R::UpdateItem { item: off });
        r.advance(1);
        restart(&mut r);
        r.advance(3 * 86_400);
        assert!(r.get(id).item.enabled);
        // Switched off and on again by hand: nothing pending.
        let mut off = r.get(id).item;
        off.enabled = false;
        r.ok(R::UpdateItem { item: off.clone() });
        off.enabled = true;
        r.ok(R::UpdateItem { item: off });
        assert!(r.d.runtime.switched_off.is_empty());
        // A pause is not switching off.
        r.ok(R::Pause { id, minutes: 600 });
        r.advance(86_400 / 2);
        assert!(r.d.runtime.switched_off.is_empty());
        // Not with autostart.
        let mut auto = item("auto", &["x.com"]);
        auto.autostart = vec![Autostart::SignIn { minutes: 30 }];
        auto.reenable = Some(Reenable {
            days: vec![0],
            times: vec![0],
        });
        assert_eq!(r.err(R::CreateItem { item: auto }), ErrorCode::BadRequest);
        // Export keeps it.
        let Reply::Backup { backup } = r.ok(R::Export { password: None }) else {
            unreachable!()
        };
        assert!(backup.items.iter().any(|i| i.reenable.is_some()));
    }

    #[test]
    fn first_day_of_the_week_setting() {
        use stillwater_core::allowance::{Allowance, Period};
        // The rig starts on Friday 2027-01-15 08:00 UTC.
        let mut r = Rig::new();
        let mut i = item("weekly", &["video.example"]);
        i.allowance = Allowance::Daily {
            minutes: 60,
            period: Period::Week,
        };
        let id = r.create(i);
        r.d.tick();
        r.d.handle_watch(FromWatch::Usage {
            items: vec![(id, 60)],
        });
        for _ in 0..59 {
            r.d.handle_watch(FromWatch::Usage {
                items: vec![(id, 60)],
            });
        }
        r.advance(1);
        // Used up until Monday.
        let monday = Timestamp::from_second(1_800_000_000 + 3 * 86_400 - 8 * 3600)
            .unwrap_or(Timestamp::UNIX_EPOCH);
        assert_eq!(
            r.get(id).status,
            ItemStatus::Blocking {
                until: Some(monday)
            }
        );
        let Reply::Settings { mut settings } = r.ok(R::GetSettings) else {
            unreachable!()
        };
        assert_eq!(settings.week_starts_on, 0);
        // Out of range.
        settings.week_starts_on = 7;
        assert_eq!(
            r.err(R::UpdateSettings {
                settings: settings.clone()
            }),
            ErrorCode::BadRequest
        );
        // Saturday start: the week running now goes on to the first
        // Saturday after Monday, so nothing renews tomorrow.
        settings.week_starts_on = 5;
        r.ok(R::UpdateSettings {
            settings: settings.clone(),
        });
        let next_sat = Timestamp::from_second(1_800_000_000 + 8 * 86_400 - 8 * 3600)
            .unwrap_or(Timestamp::UNIX_EPOCH);
        r.advance(86_400);
        assert_eq!(
            r.get(id).status,
            ItemStatus::Blocking {
                until: Some(next_sat)
            }
        );
        let Reply::Settings { settings: now_set } = r.ok(R::GetSettings) else {
            unreachable!()
        };
        assert!(now_set.week_transition.is_some());
        // A transition sent back by a client is ignored.
        let mut forged = now_set.clone();
        forged.week_transition = None;
        r.ok(R::UpdateSettings { settings: forged });
        assert_eq!(
            r.get(id).status,
            ItemStatus::Blocking {
                until: Some(next_sat)
            }
        );
        // With the rule locked, the day can't move.
        let mut locked_item = r.get(id).item;
        locked_item.lock =
            Some(Lock::new(LockKind::Code { length: 8 }).unwrap_or_else(|e| unreachable!("{e}")));
        r.ok(R::UpdateItem { item: locked_item });
        let mut sunday = now_set;
        sunday.week_starts_on = 6;
        assert_eq!(
            r.err(R::UpdateSettings { settings: sunday }),
            ErrorCode::Locked
        );
    }

    #[test]
    fn prompt_wait_cannot_be_served_in_advance() {
        let mut r = Rig::new();
        let mut i = item("yt", &["youtube.com"]);
        i.prompt = Some(stillwater_core::item::Prompt {
            wait_secs: 30,
            ask_intent: false,
            max_minutes: 15,
            per_day: 0,
            cooldown_secs: 0,
        });
        i.allowance = stillwater_core::allowance::Allowance::Unlimited;
        let id = r.create(i);
        r.d.tick();
        let start = R::StartSession {
            id,
            minutes: 1,
            intent: String::new(),
        };
        r.ok(R::OpenPrompt { id });
        r.advance(30);
        r.ok(start.clone());
        // During the visit, opening the prompt starts no wait.
        r.ok(R::OpenPrompt { id });
        r.advance(40);
        r.ok(R::EndSession { id });
        // Straight after the visit: the earlier wait doesn't count.
        assert_eq!(r.err(start.clone()), ErrorCode::BadRequest);
        r.ok(R::OpenPrompt { id });
        r.advance(30);
        r.ok(start);
    }

    #[test]
    fn gentle_prompt_session() {
        let mut r = Rig::new();
        let mut i = item("yt", &["youtube.com"]);
        i.prompt = Some(stillwater_core::item::Prompt {
            wait_secs: 20,
            ask_intent: true,
            max_minutes: 15,
            per_day: 1,
            cooldown_secs: 0,
        });
        i.allowance = stillwater_core::allowance::Allowance::Daily {
            minutes: 60,
            period: stillwater_core::allowance::Period::Day,
        };
        let id = r.create(i);
        r.d.tick();
        assert!(matches!(
            r.get(id).status,
            ItemStatus::Gated {
                sessions_left: Some(1),
                ..
            }
        ));
        // No prompt opened yet, no intent, too long: refused.
        let start = |m: u32, intent: &str| R::StartSession {
            id,
            minutes: m,
            intent: intent.into(),
        };
        assert_eq!(r.err(start(5, "watch a lecture")), ErrorCode::BadRequest);
        let Reply::Prompt { wait_left_secs } = r.ok(R::OpenPrompt { id }) else {
            unreachable!()
        };
        assert_eq!(wait_left_secs, 20);
        r.advance(10);
        assert_eq!(r.err(start(5, "watch a lecture")), ErrorCode::BadRequest);
        r.advance(10);
        assert_eq!(r.err(start(5, "")), ErrorCode::BadRequest);
        // 40 characters by default.
        assert_eq!(r.err(start(5, "watch a lecture")), ErrorCode::BadRequest);
        let long = "watch the linear algebra lecture for class";
        assert_eq!(r.err(start(16, long)), ErrorCode::BadRequest);
        let Reply::Settings { mut settings } = r.ok(R::GetSettings) else {
            unreachable!()
        };
        settings.min_intent_chars = 10;
        r.ok(R::UpdateSettings { settings });
        r.ok(start(5, "watch a lecture"));
        let v = r.get(id);
        assert!(matches!(
            v.status,
            ItemStatus::Allowed {
                remaining_secs: 300
            }
        ));
        assert_eq!(
            v.session.map(|s| s.intent).as_deref(),
            Some("watch a lecture")
        );
        // Behind a prompt, sites stay reachable at the network level.
        assert!(!r.hosts().contains("youtube.com"));
        // Time's up: back behind the prompt, and the one visit is used.
        r.advance(301);
        r.d.tick();
        assert!(r.get(id).status.is_blocking());
    }

    #[test]
    fn unlimited_allowance_and_impossible_ones() {
        use stillwater_core::allowance::{Allowance, Period};
        let mut r = Rig::new();
        // "30 hours a day" is refused, from the UI, the CLI or a backup.
        let mut bad_one = item("too much", &["reddit.com"]);
        bad_one.allowance = Allowance::Daily {
            minutes: 30 * 60,
            period: Period::Day,
        };
        assert_eq!(
            r.err(R::CreateItem { item: bad_one }),
            ErrorCode::BadRequest
        );
        // Unlimited behind a prompt: a visit opens like any other.
        let mut i = item("yt", &["youtube.com"]);
        i.allowance = Allowance::Unlimited;
        i.prompt = Some(stillwater_core::item::Prompt {
            wait_secs: 0,
            ask_intent: false,
            max_minutes: 15,
            per_day: 0,
            cooldown_secs: 0,
        });
        let until = r
            .now()
            .checked_add(SignedDuration::from_hours(2))
            .unwrap_or(r.now());
        i.lock = Some(Lock {
            kinds: vec![LockKind::Until { at: until }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        let id = r.create(i);
        r.d.tick();
        assert!(matches!(
            r.get(id).status,
            ItemStatus::Gated {
                remaining_secs: None,
                ..
            }
        ));
        r.ok(R::OpenPrompt { id });
        r.ok(R::StartSession {
            id,
            minutes: 15,
            intent: String::new(),
        });
        assert!(matches!(
            r.get(id).status,
            ItemStatus::Allowed {
                remaining_secs: 900
            }
        ));
        // Locked: dropping the prompt loosens; a time allowance tightens.
        let v = r.get(id).item;
        let mut no_prompt = v.clone();
        no_prompt.prompt = None;
        assert_eq!(r.err(R::UpdateItem { item: no_prompt }), ErrorCode::Locked);
        let mut daily = v.clone();
        daily.allowance = Allowance::Daily {
            minutes: 30,
            period: Period::Day,
        };
        r.ok(R::UpdateItem {
            item: daily.clone(),
        });
        // ...and going back to unlimited is refused while locked.
        assert_eq!(r.err(R::UpdateItem { item: v }), ErrorCode::Locked);
    }

    #[test]
    fn allowance_only_at_some_times() {
        use stillwater_core::allowance::{Allowance, Period};
        use stillwater_core::schedule::{TimeRange, WeekSchedule};
        // Friday 2027-01-15 08:00 UTC.
        let mut r = Rig::new();
        let every_day = |s: &str| {
            let range = s.parse::<TimeRange>().unwrap_or(TimeRange::WHOLE_DAY);
            Some(WeekSchedule::on_days(&[0, 1, 2, 3, 4, 5, 6], &[range]))
        };
        // Limiting "no allowance" to some times makes no sense.
        let mut none = item("none", &["reddit.com"]);
        none.allowance_during = every_day("13:00-17:00");
        assert_eq!(r.err(R::CreateItem { item: none }), ErrorCode::BadRequest);
        let mut i = item("reddit", &["reddit.com"]);
        i.allowance = Allowance::Daily {
            minutes: 20,
            period: Period::Day,
        };
        i.allowance_during = every_day("09:00-17:00");
        i.lock =
            Some(Lock::new(LockKind::Code { length: 8 }).unwrap_or_else(|e| unreachable!("{e}")));
        let id = r.create(i);
        r.d.tick();
        // 08:00: blocked (in the hosts file too) until 09:00.
        assert_eq!(
            r.get(id).status,
            ItemStatus::Blocking {
                until: r.now().checked_add(SignedDuration::from_hours(1)).ok()
            }
        );
        assert!(r.hosts().contains("reddit.com"));
        r.advance(3600);
        assert_eq!(
            r.get(id).status,
            ItemStatus::Allowed {
                remaining_secs: 1200
            }
        );
        assert!(!r.hosts().contains("reddit.com"));
        // Locked: fewer times are fine; more, or all times, are not.
        let v = r.get(id).item;
        let mut narrower = v.clone();
        narrower.allowance_during = every_day("13:00-17:00");
        r.ok(R::UpdateItem {
            item: narrower.clone(),
        });
        assert_eq!(r.err(R::UpdateItem { item: v }), ErrorCode::Locked);
        let mut all = narrower;
        all.allowance_during = None;
        assert_eq!(r.err(R::UpdateItem { item: all }), ErrorCode::Locked);
        r.d.tick();
        assert!(r.get(id).status.is_blocking());
        assert!(r.hosts().contains("reddit.com"));
    }

    #[test]
    fn export_import_round_trip() {
        let mut r = Rig::new();
        let mut locked = item("locked", &["reddit.com"]);
        locked.lock = Some(Lock {
            kinds: vec![LockKind::Code { length: 8 }],
            state: stillwater_core::LockState::default(),
            hold_while_active: false,
        });
        let lid = r.create(locked);
        r.create(item("free", &["x.com"]));
        let Reply::Backup { backup } = r.ok(R::Export { password: None }) else {
            unreachable!()
        };
        assert_eq!(backup.items.len(), 2);
        let json = serde_json::to_string(&backup).unwrap_or_default();
        assert!(!json.contains("open_until"));

        // Replace: the locked block stays, the free one is replaced.
        let Reply::Imported {
            created, skipped, ..
        } = r.ok(R::Import {
            backup: backup.clone(),
            replace: true,
            password: None,
            skip_networks: false,
        })
        else {
            unreachable!()
        };
        assert_eq!(created.len(), 2);
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert!(r.get(lid).locked);

        // A locked settings lock is not loosened by importing.
        let s = Settings {
            extension_enforcement: true,
            protection_lock: Some(Lock {
                kinds: vec![LockKind::Code { length: 8 }],
                state: stillwater_core::LockState::default(),
                hold_while_active: false,
            }),
            ..Settings::default()
        };
        r.ok(R::UpdateSettings { settings: s });
        let mut b = backup;
        b.settings.extension_enforcement = false;
        let Reply::Imported {
            settings_applied, ..
        } = r.ok(R::Import {
            backup: b,
            replace: false,
            password: None,
            skip_networks: false,
        })
        else {
            unreachable!()
        };
        assert!(!settings_applied);
        let Reply::Settings { settings } = r.ok(R::GetSettings) else {
            unreachable!()
        };
        assert!(settings.extension_enforcement);
    }

    #[test]
    #[allow(clippy::too_many_lines)] // create, migrate, update and import in turn
    fn prompt_cooldown_folds_into_the_reentry_wait() {
        use stillwater_core::allowance::Allowance;
        use stillwater_core::item::{Prompt, Reentry, ReentryReset};
        let mut r = Rig::new();
        let prompt = |cooldown_secs| Prompt {
            wait_secs: 0,
            ask_intent: false,
            max_minutes: 15,
            per_day: 0,
            cooldown_secs,
        };
        let wait = |wait_secs| {
            Some(Reentry {
                wait_secs,
                add_secs: 0,
                reset: ReentryReset::Day,
            })
        };
        let secs = |t: Timestamp, s: i64| t.checked_add(SignedDuration::from_secs(s)).ok();
        // An older client creates a rule with a cooldown: stored as the
        // re-entry wait.
        let mut i = item("yt", &["youtube.com"]);
        i.allowance = Allowance::Unlimited;
        i.prompt = Some(prompt(600));
        let id = r.create(i);
        let v = r.get(id).item;
        assert_eq!(v.prompt.as_ref().map(|p| p.cooldown_secs), Some(0));
        assert_eq!(v.reentry, wait(600));
        // A visit; once it ends the wait holds.
        r.ok(R::OpenPrompt { id });
        let start = r.now();
        r.ok(R::StartSession {
            id,
            minutes: 5,
            intent: String::new(),
        });
        r.advance(300);
        let ended = start
            .checked_add(SignedDuration::from_secs(300))
            .unwrap_or(start);
        assert_eq!(
            r.get(id).status,
            ItemStatus::Blocking {
                until: secs(ended, 600)
            }
        );

        // An older state file (cooldown in the prompt, no wait) is
        // migrated when the daemon starts, saved, and the cooldown after
        // the visit that already ended still holds.
        if let Some(it) = r.d.state.item_mut(id) {
            it.prompt = Some(prompt(1800));
            it.reentry = None;
        }
        r.d.store
            .save_state(&r.d.state)
            .unwrap_or_else(|e| unreachable!("{e}"));
        restart(&mut r);
        let on_disk = r.d.store.load_state().unwrap_or_default();
        let stored = on_disk.item(id).cloned().unwrap_or_else(|| unreachable!());
        assert_eq!(stored.prompt.as_ref().map(|p| p.cooldown_secs), Some(0));
        assert_eq!(stored.reentry, wait(1800));
        r.advance(60);
        assert_eq!(
            r.get(id).status,
            ItemStatus::Blocking {
                until: secs(ended, 1800)
            }
        );

        // Locked: an older client re-sending its cooldown is no change; a
        // shorter one is a loosening; a longer one tightens.
        let mut locked = r.get(id).item;
        locked.lock =
            Some(Lock::new(LockKind::Code { length: 8 }).unwrap_or_else(|e| unreachable!("{e}")));
        r.ok(R::UpdateItem { item: locked });
        let old_client = |r: &Rig, cooldown| {
            let mut i =
                r.d.state
                    .item(id)
                    .cloned()
                    .unwrap_or_else(|| unreachable!());
            i.prompt = Some(prompt(cooldown));
            i.reentry = None;
            i
        };
        let same = old_client(&r, 1800);
        r.ok(R::UpdateItem { item: same });
        assert_eq!(r.get(id).item.reentry, wait(1800));
        let shorter = old_client(&r, 600);
        assert_eq!(r.err(R::UpdateItem { item: shorter }), ErrorCode::Locked);
        let longer = old_client(&r, 3600);
        r.ok(R::UpdateItem { item: longer });
        let v = r.get(id).item;
        assert_eq!(v.reentry, wait(3600));
        assert_eq!(v.prompt.as_ref().map(|p| p.cooldown_secs), Some(0));

        // A backup with a cooldown comes back with the wait.
        let Reply::Backup { mut backup } = r.ok(R::Export { password: None }) else {
            unreachable!()
        };
        for b in &mut backup.items {
            b.prompt = Some(prompt(900));
            b.reentry = None;
        }
        let Reply::Imported { created, .. } = r.ok(R::Import {
            backup,
            replace: false,
            password: None,
            skip_networks: false,
        }) else {
            unreachable!()
        };
        assert_eq!(created.len(), 1);
        let v = r.get(created[0]).item;
        assert_eq!(v.reentry, wait(900));
        assert_eq!(v.prompt.as_ref().map(|p| p.cooldown_secs), Some(0));
    }

    #[test]
    fn in_use_follows_usage_reports() {
        use stillwater_core::allowance::{Allowance, Period};
        let mut r = Rig::new();
        let mut i = item("yt", &["youtube.com"]);
        i.allowance = Allowance::Daily {
            minutes: 60,
            period: Period::Day,
        };
        let id = r.create(i);
        r.d.tick();
        assert!(!r.get(id).in_use);
        let used = |r: &mut Rig, secs: u64| {
            r.d.handle_watch(FromWatch::Usage {
                items: vec![(id, secs)],
            });
        };
        // A report without counted time is not use.
        used(&mut r, 0);
        assert!(!r.get(id).in_use);
        used(&mut r, 5);
        let v = r.get(id);
        assert!(v.in_use);
        let j = serde_json::to_value(&v).unwrap_or_default();
        assert_eq!(j["in_use"], serde_json::json!(true));
        r.advance(stillwater_proto::IN_USE_SECS);
        assert!(r.get(id).in_use);
        // More than ten seconds after the last use: no longer, and left
        // out of the JSON.
        r.advance(1);
        let v = r.get(id);
        assert!(!v.in_use);
        let j = serde_json::to_value(&v).unwrap_or_default();
        assert!(j.get("in_use").is_none());
        // Not kept across a restart.
        used(&mut r, 5);
        restart(&mut r);
        assert!(!r.get(id).in_use);
    }

    #[test]
    fn interval_ends_with_allowance_during() {
        use stillwater_core::allowance::{Allowance, Period};
        use stillwater_core::schedule::{Schedule, TimeRange, WeekSchedule};
        // Friday 2027-01-15 08:00 UTC.
        let mut r = Rig::new();
        let every_day = |s: &str| {
            let range = s.parse::<TimeRange>().unwrap_or(TimeRange::WHOLE_DAY);
            WeekSchedule::on_days(&[0, 1, 2, 3, 4, 5, 6], &[range])
        };
        let at = |h: i8, m: i8| {
            jiff::civil::date(2027, 1, 15)
                .at(h, m, 0, 0)
                .to_zoned(TimeZone::UTC)
                .ok()
                .map(|z| z.timestamp())
        };
        let mut i = item("reddit", &["reddit.com"]);
        i.allowance = Allowance::Daily {
            minutes: 20,
            period: Period::Day,
        };
        i.allowance_during = Some(every_day("09:00-17:00"));
        let id = r.create(i);
        r.d.tick();
        // 08:00: the allowance doesn't apply yet.
        let v = r.get(id);
        assert!(v.status.is_blocking());
        assert_eq!(v.interval_ends, None);
        // 09:00: allowed until 17:00.
        r.advance(3600);
        let v = r.get(id);
        assert!(matches!(v.status, ItemStatus::Allowed { .. }));
        assert_eq!(v.interval_ends, at(17, 0));
        let j = serde_json::to_value(&v).unwrap_or_default();
        assert_eq!(
            j["interval_ends"],
            serde_json::json!("2027-01-15T17:00:00Z")
        );
        // The rule's own run ending sooner ends the stretch sooner.
        let mut v = r.get(id).item;
        v.schedule = Schedule::Weekly(every_day("08:00-12:30"));
        r.ok(R::UpdateItem { item: v.clone() });
        assert_eq!(r.get(id).interval_ends, at(12, 30));
        // So does its end time.
        v.ends_at = at(10, 0);
        r.ok(R::UpdateItem { item: v.clone() });
        assert_eq!(r.get(id).interval_ends, at(10, 0));
        // Allowed all the time, for good: nothing ends within a week.
        v.ends_at = None;
        v.schedule = Schedule::Always;
        v.allowance_during = None;
        r.ok(R::UpdateItem { item: v.clone() });
        let v2 = r.get(id);
        assert_eq!(v2.interval_ends, None);
        let j = serde_json::to_value(&v2).unwrap_or_default();
        assert!(j.get("interval_ends").is_none());
        // No allowance: nothing to report.
        v.allowance = Allowance::None;
        v.schedule = Schedule::Weekly(every_day("08:00-12:30"));
        r.ok(R::UpdateItem { item: v });
        assert_eq!(r.get(id).interval_ends, None);
    }

    #[test]
    fn sessions_left_while_a_session_is_open() {
        use stillwater_core::allowance::Allowance;
        let mut r = Rig::new();
        let mut i = item("yt", &["youtube.com"]);
        i.allowance = Allowance::Unlimited;
        i.prompt = Some(stillwater_core::item::Prompt {
            wait_secs: 0,
            ask_intent: false,
            max_minutes: 15,
            per_day: 2,
            cooldown_secs: 0,
        });
        let id = r.create(i);
        r.d.tick();
        assert_eq!(r.get(id).sessions_left, Some(2));
        r.ok(R::OpenPrompt { id });
        r.ok(R::StartSession {
            id,
            minutes: 5,
            intent: String::new(),
        });
        // A visit is open: the status no longer says, the view does.
        let v = r.get(id);
        assert!(matches!(v.status, ItemStatus::Allowed { .. }));
        assert_eq!(v.sessions_left, Some(1));
        let j = serde_json::to_value(&v).unwrap_or_default();
        assert_eq!(j["sessions_left"], serde_json::json!(1));
        r.advance(301);
        assert_eq!(r.get(id).sessions_left, Some(1));
        // No daily limit: absent.
        let mut v = r.get(id).item;
        if let Some(p) = &mut v.prompt {
            p.per_day = 0;
        }
        r.ok(R::UpdateItem { item: v });
        let v = r.get(id);
        assert_eq!(v.sessions_left, None);
        let j = serde_json::to_value(&v).unwrap_or_default();
        assert!(j.get("sessions_left").is_none());
    }
}
