//! Wire protocol for the control socket (`/run/stillwater/ctl.sock`).
//!
//! One JSON object per line in each direction: a [`Request`] from the
//! client, a [`Response`] from the daemon. Python and JavaScript clients use
//! the same shapes (see `docs/PROTOCOL.md`).

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use stillwater_core::engine::ItemStatus;
use stillwater_core::item::{BlockItem, ItemId, Settings};
use stillwater_core::lock::{LockKind, LockNeeds, LockStep};
use stillwater_core::place::{NetworkId, PlaceMode, PlaceReason};

pub const CTL_SOCKET: &str = "/run/stillwater/ctl.sock";

/// A backup of settings and blocks. Holds no secrets: no friend password,
/// no API key, no lock codes and no lock state (only what kind of lock).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Backup {
    /// Always `stillwater-backup`.
    pub format: String,
    pub version: u32,
    pub exported_at: Timestamp,
    pub settings: Settings,
    pub items: Vec<BlockItem>,
    /// Saved networks, encrypted with the backup password. Left out when
    /// the backup was made without one (items that used networks then
    /// come back with `needs_networks`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub networks: Option<SealedNetworks>,
}

/// Saved networks inside a backup: JSON encrypted with XChaCha20-Poly1305
/// under a key derived from the backup password with Argon2id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedNetworks {
    /// `argon2id`
    pub kdf: String,
    /// Argon2 memory in KiB, passes and lanes.
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    /// Hex.
    pub salt: String,
    /// `xchacha20poly1305`
    pub cipher: String,
    /// Hex, 24 bytes.
    pub nonce: String,
    /// Hex ciphertext with its tag.
    pub data: String,
}

/// A downloaded blocklist (`preset:adult-mega`, `preset:custom-NAME`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListInfo {
    pub preset: String,
    pub url: String,
    /// Shipped with Stillwater (not one of the user's own lists).
    pub builtin: bool,
    pub entries: usize,
    pub updated_at: Option<Timestamp>,
    pub error: Option<String>,
    pub downloading: bool,
}

pub const BACKUP_FORMAT: &str = "stillwater-backup";
pub const BACKUP_VERSION: u32 = 1;

/// Something that opens a lock.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Proof {
    /// The code previously shown by `RequestUnlock`.
    Code { code: String },
    /// The friend password.
    Friend { password: String },
    /// Your own lock password (password locks).
    Password { password: String },
}

/// Which lock a request targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum LockTarget {
    Item(ItemId),
    Protection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Status,
    GetItem {
        id: ItemId,
    },
    /// Create an item. `id`, lock state and other daemon-owned fields are
    /// ignored and assigned by the daemon.
    CreateItem {
        item: BlockItem,
    },
    /// Replace an item. Loosening needs its lock open.
    UpdateItem {
        item: BlockItem,
    },
    DeleteItem {
        id: ItemId,
    },
    /// Pause for some minutes (a loosening).
    Pause {
        id: ItemId,
        minutes: u32,
    },
    /// Ask what a lock needs; for code locks this also issues a fresh code,
    /// and for cooldown locks it starts the cooldown. A combined lock (two
    /// or more kinds) answers with [`UnlockInfo::Steps`]; so does any lock
    /// when `steps` is true.
    RequestUnlock {
        target: LockTarget,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        steps: bool,
    },
    /// Give one proof (`proof`) or several (`proofs`); both may be used.
    /// A one-kind lock opened by a single `proof` answers `done`; a
    /// combined lock, or a request with `proofs` (even empty: "open now if
    /// every step is done"), answers with [`UnlockInfo::Steps`].
    Unlock {
        target: LockTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<Proof>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proofs: Option<Vec<Proof>>,
    },
    /// Close a lock again straight away.
    Relock {
        target: LockTarget,
    },
    GetSettings,
    UpdateSettings {
        settings: Settings,
    },
    /// Disable every item. Needs every relevant lock open, or the friend
    /// password when it is a master key.
    EmergencyStop {
        proof: Option<Proof>,
    },
    /// Set the friend password (≥ 17 characters). Replacing an existing one
    /// needs the current one.
    SetFriendPassword {
        password: String,
        current: Option<String>,
    },
    /// Generate a random friend password of 32, 64 or 128 characters; it is
    /// returned once and never stored in plain text.
    GenerateFriendPassword {
        length: u16,
        current: Option<String>,
    },
    FriendStatus,
    /// Whether uninstalling is currently allowed.
    CanUninstall,
    /// Store (or with `None`, remove) the API key for a cloud image
    /// filter. Root-only on disk; never sent back.
    SetVisionApiKey {
        key: Option<String>,
    },
    /// Turn admin rights off for `minutes` (the first time: a 5-minute
    /// trial; at most 24 h). Can only be extended, never shortened.
    /// `harden_boot` also removes GRUB's recovery entries.
    Nuclear {
        minutes: u32,
        #[serde(default)]
        harden_boot: bool,
    },
    /// End nuclear mode early: needs the friend password.
    NuclearRelease {
        password: String,
    },
    /// Device block: keep the screen locked, keep you logged out, or keep
    /// the computer off for `minutes` (the first time: a 5-minute trial; at
    /// most 24 h). Can only be extended, never shortened.
    Device {
        action: DeviceAction,
        minutes: u32,
    },
    /// Stillwater Writer met its goal: end its session item (only items
    /// made as Writer sessions).
    WriterDone {
        id: ItemId,
    },
    /// Ask for a break from an item with a break rule: returns the code to
    /// type (empty when none is needed).
    RequestBreak {
        id: ItemId,
    },
    /// Take the break (with the code typed back).
    TakeBreak {
        id: ItemId,
        #[serde(default)]
        code: String,
    },
    /// End a device block early: needs the friend password.
    DeviceRelease {
        password: String,
    },
    /// All settings and blocks as a [`Backup`]. With a `password` (at
    /// least 8 characters) saved networks are included, encrypted;
    /// without one they are left out.
    Export {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
    },
    /// Restore a [`Backup`]. Blocks are added as new ones; with `replace`,
    /// unlocked existing blocks are deleted first. Settings go through the
    /// usual rules, so nothing locked is loosened. A backup with networks
    /// needs its `password` (a wrong one imports nothing), or
    /// `skip_networks` to restore without them.
    Import {
        backup: Backup,
        #[serde(default)]
        replace: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        skip_networks: bool,
    },
    /// Networks the UI can offer: the current connections, Wi-Fi in
    /// range and the saved networks. `rescan` asks NetworkManager for a
    /// fresh Wi-Fi scan (list again a few seconds later). `saved_only`
    /// skips asking NetworkManager (which can take seconds) and gives the
    /// saved networks with empty `current` and `nearby`.
    ListNetworks {
        #[serde(default)]
        rescan: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        saved_only: bool,
    },
    /// Save a network from `list_networks` by its `key`. With `add_to`,
    /// add the access points of a Wi-Fi network to that saved network
    /// instead (same name; refused when it would loosen a locked block).
    SaveNetwork {
        key: String,
        #[serde(default)]
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        add_to: Option<NetworkId>,
    },
    RenameNetwork {
        id: NetworkId,
        label: String,
    },
    /// Forget a saved network and remove it from every block. Refused
    /// while that would loosen a locked block (one that is in force
    /// “only on” it).
    ForgetNetwork {
        id: NetworkId,
    },
    /// Start a gentle prompt's wait for an item.
    OpenPrompt {
        id: ItemId,
    },
    /// Answer an item's gentle prompt: let me in for `minutes`.
    StartSession {
        id: ItemId,
        minutes: u32,
        #[serde(default)]
        intent: String,
    },
    /// Close a gentle-prompt session early.
    EndSession {
        id: ItemId,
    },
    /// Pomodoro without auto start: begin the next work round now.
    StartRound {
        id: ItemId,
    },
    /// "Never mind": close the apps held behind an item's prompt.
    DismissAppPrompt {
        id: ItemId,
    },
    /// Downloaded blocklists and their state.
    Lists,
    /// Download every list again now.
    RefreshLists,
    /// Usage statistics for the last `days` days (today included).
    Stats {
        days: u32,
    },
    /// Delete all usage statistics.
    ClearStats,
}

/// One day of usage statistics: seconds per `site:HOST` / `app:CLASS`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayStats {
    pub date: String,
    pub secs: std::collections::BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemView {
    pub item: BlockItem,
    pub status: ItemStatus,
    pub locked: bool,
    /// Seconds used in the current allowance period.
    #[serde(default)]
    pub used_secs: u64,
    /// Open gentle-prompt session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<stillwater_core::allowance::Session>,
    /// Pomodoro items: where the cycle is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<CycleView>,
    /// Items with places: the networks and whether they put the item in
    /// force here. Absent for items in force anywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub places: Option<ItemPlacesView>,
    /// Items with a re-entry wait: entries in the current reset period,
    /// the next wait, and until when it holds the item back now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reentry: Option<stillwater_core::allowance::ReentryInfo>,
    /// Use of this rule was counted within the last [`IN_USE_SECS`]
    /// (a matching page or app is open and in use). Absent when false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub in_use: bool,
    /// While the rule's allowance applies now: when the current allowed
    /// stretch ends (the earliest of the end of the `allowance_during`
    /// times, the end of the schedule's current run, and `ends_at`).
    /// Absent otherwise, or when that is more than 7 days away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ends: Option<Timestamp>,
    /// Rules with a gentle prompt limited per day: passes left today
    /// (also while a visit is open).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions_left: Option<u32>,
}

/// A rule counts as in use for this long after its last counted use (the
/// watcher reports use every 5 s).
pub const IN_USE_SECS: i64 = 10;

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's signature
fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkKind {
    Wifi,
    Wired,
}

/// A saved network as shown next to an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkRef {
    pub id: NetworkId,
    pub label: String,
    pub kind: NetworkKind,
    /// The Wi-Fi name, or the wired subnet.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemPlacesView {
    pub mode: PlaceMode,
    pub networks: Vec<NetworkRef>,
    #[serde(default)]
    pub needs_networks: bool,
    /// Places alone would let this item be in force right now.
    pub in_force_here: bool,
    pub reason: PlaceReason,
}

/// What the daemon knows about the network right now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkStatusView {
    /// The network is being checked (only while some block uses places).
    pub checked: bool,
    /// Every connection was identified.
    pub confirmed: bool,
    pub connections: Vec<ConnectionView>,
    /// Saved networks the computer is on.
    pub here: Vec<NetworkRef>,
    /// Saved networks at the last confirmed moment (what “only on”
    /// blocks hold on to while locked and the network is unknown).
    pub last_confirmed: Vec<NetworkRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionView {
    /// `wifi`, `wired`, or `null` when it could not be identified.
    pub kind: Option<NetworkKind>,
    pub device: String,
    /// SSID, or the wired subnet (empty when unknown).
    pub name: String,
    /// The saved network it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<NetworkRef>,
    /// A saved Wi-Fi name through an access point (or a saved gateway on
    /// a subnet) that is not saved: offer `save_network` with `add_to`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown_access_point_of: Option<NetworkRef>,
}

/// A network the UI can offer to save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkCandidate {
    /// Pass to `save_network`.
    pub key: String,
    pub kind: NetworkKind,
    /// SSID, or `Wired (DEVICE)`.
    pub name: String,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssid: Option<String>,
    /// Access points (lowercase MACs) seen with this name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bssids: Vec<String>,
    /// Strongest signal, 0–100 (Wi-Fi).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<u8>,
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subnet: Option<String>,
    /// Already saved as this network (every access point listed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_as: Option<NetworkId>,
    /// A saved network with this Wi-Fi name lacks some of these access
    /// points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partly_saved_as: Option<NetworkId>,
    /// False when it cannot be identified well enough (a wired gateway
    /// whose MAC is not known yet).
    pub can_save: bool,
}

/// A saved network. Never holds passwords or other credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedNetworkView {
    pub id: NetworkId,
    pub label: String,
    pub kind: NetworkKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssid: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bssids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subnet: Option<String>,
    pub saved_at: Timestamp,
    /// The computer is on it now.
    pub here: bool,
    /// Items that list it.
    pub used_by: Vec<ItemId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworksView {
    pub status: NetworkStatusView,
    pub current: Vec<NetworkCandidate>,
    pub nearby: Vec<NetworkCandidate>,
    pub saved: Vec<SavedNetworkView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleView {
    pub round: u32,
    pub rounds: u32,
    /// work | break | waiting
    pub phase: String,
    pub left_secs: i64,
}

/// An app paused behind a gentle prompt: the UI asks, then the daemon
/// resumes it (session started) or closes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPromptView {
    pub item: ItemId,
    /// The app's name, for the question.
    pub app: String,
    pub since: Timestamp,
    /// The paused processes (so the question can sit over their window).
    #[serde(default)]
    pub pids: Vec<i32>,
    /// A terminal program: it was closed, not paused (a paused terminal
    /// job can't be carried on from outside its shell). Answer the
    /// question, then start it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
    /// A terminal program left running (its rule doesn't close terminal
    /// programs): its window is kept out of reach until this is answered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusView {
    pub now: Timestamp,
    pub items: Vec<ItemView>,
    /// Apps held (paused) behind a gentle prompt, waiting for an answer.
    #[serde(default)]
    pub app_prompts: Vec<AppPromptView>,
    /// Running apps with their own web engine (when that check is on).
    #[serde(default)]
    pub web_apps: Vec<String>,
    /// Breaks asked for from a block page lately: (item, when).
    #[serde(default)]
    pub break_asks: Vec<(ItemId, Timestamp)>,
    pub hosts_entries: usize,
    pub friend_password_set: bool,
    pub version: String,
    /// Whether the watcher is connected to the daemon.
    #[serde(default)]
    pub watcher_connected: bool,
    /// Browser extensions currently connected (as last reported).
    #[serde(default)]
    pub extensions: Vec<watch::ExtensionReport>,
    /// An API key for cloud image filtering is stored.
    #[serde(default)]
    pub vision_key_set: bool,
    /// Admin rights are off until then (nuclear mode).
    #[serde(default)]
    pub nuclear_until: Option<Timestamp>,
    /// The 5-minute nuclear trial has been completed.
    #[serde(default)]
    pub nuclear_trial_done: bool,
    /// A device block in force.
    #[serde(default)]
    pub device: Option<DeviceView>,
    /// The 5-minute device-block trial has been completed.
    #[serde(default)]
    pub device_trial_done: bool,
    /// The network the computer is on (for blocks with places).
    #[serde(default)]
    pub network: NetworkStatusView,
}

/// What a device block does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceAction {
    LockScreen,
    LogOut,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceView {
    pub action: DeviceAction,
    pub until: Timestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UnlockInfo {
    Needs {
        needs: LockNeeds,
    },
    /// A code to type back. Shown once; a new request issues a new code.
    Code {
        code: String,
        expires: Timestamp,
    },
    /// Combined locks (and requests asking for steps): every step and
    /// where it stands. The lock opens when all are done at once.
    Steps {
        open: bool,
        /// When an open lock closes again (`null`: when relocked).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        open_until: Option<Timestamp>,
        /// The rule is in force and the lock never opens then (never while
        /// in force, or an outside-schedule step): nothing was started, no
        /// code issued and no proof is taken until its schedule is over.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        held: bool,
        steps: Vec<UnlockStep>,
    },
}

/// One step of a lock, as sent to clients: a [`LockStep`], plus a fresh
/// code to type for a code step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlockStep {
    #[serde(flatten)]
    pub step: LockStep,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Pong {
        version: String,
    },
    Status(StatusView),
    Item(ItemView),
    Created {
        id: ItemId,
    },
    Done,
    Unlock(UnlockInfo),
    Settings {
        settings: Settings,
    },
    GeneratedPassword {
        password: String,
    },
    FriendStatus {
        set: bool,
        locked_out_until: Option<Timestamp>,
    },
    CanUninstall {
        allowed: bool,
        reason: Option<String>,
    },
    Nuclear {
        until: Timestamp,
        trial: bool,
    },
    Device {
        until: Timestamp,
        trial: bool,
    },
    BreakCode {
        code: String,
        left_today: u32,
    },
    Backup {
        backup: Backup,
    },
    Lists {
        lists: Vec<ListInfo>,
    },
    Stats {
        days: Vec<DayStats>,
    },
    /// Answer to `OpenPrompt`.
    Prompt {
        wait_left_secs: u64,
    },
    Networks(NetworksView),
    NetworkSaved {
        network: SavedNetworkView,
    },
    Imported {
        created: Vec<ItemId>,
        /// What was left out, and why.
        skipped: Vec<String>,
        settings_applied: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    NotFound,
    /// The change loosens something and its lock is closed.
    Locked,
    /// Wrong code or password.
    WrongProof,
    /// Too many wrong attempts; try later.
    RateLimited,
    PermissionDenied,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Ok { reply: Reply },
    Error { code: ErrorCode, message: String },
}

impl Response {
    pub fn ok(reply: Reply) -> Self {
        Self::Ok { reply }
    }
    pub fn err(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Error {
            code,
            message: message.into(),
        }
    }
}

/// Lock kinds a client may ask for, re-exported for convenience.
pub type RequestedLock = LockKind;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reply_round_trips() {
        use stillwater_core::lock::LockNeeds;
        let replies = vec![
            Reply::Unlock(UnlockInfo::Needs {
                needs: LockNeeds::Friend,
            }),
            Reply::Unlock(UnlockInfo::Code {
                code: "abc".into(),
                expires: Timestamp::UNIX_EPOCH,
            }),
            Reply::Done,
            Reply::Created { id: ItemId(1) },
        ];
        for r in replies {
            let s = serde_json::to_string(&Response::ok(r)).unwrap_or_default();
            assert!(serde_json::from_str::<Response>(&s).is_ok(), "{s}");
        }
    }

    #[test]
    fn request_shape_is_stable() {
        let r = Request::Pause {
            id: ItemId(3),
            minutes: 5,
        };
        let s = serde_json::to_string(&r).unwrap_or_default();
        assert_eq!(s, r#"{"op":"pause","id":3,"minutes":5}"#);
        let t = Request::RequestUnlock {
            target: LockTarget::Protection,
            steps: false,
        };
        assert_eq!(
            serde_json::to_string(&t).unwrap_or_default(),
            r#"{"op":"request_unlock","target":{"type":"protection"}}"#
        );
    }

    #[test]
    fn unlock_shapes() {
        use stillwater_core::lock::{LockStep, StepKind, StepNeeds};
        // Old clients: one proof.
        let old: Request = serde_json::from_str(
            r#"{"op":"unlock","target":{"type":"item","id":3},"proof":{"type":"friend","password":"p"}}"#,
        )
        .unwrap_or(Request::Ping);
        assert!(matches!(
            old,
            Request::Unlock {
                proof: Some(Proof::Friend { .. }),
                proofs: None,
                ..
            }
        ));
        // Several at once.
        let new: Request = serde_json::from_str(
            r#"{"op":"unlock","target":{"type":"item","id":3},"proofs":[{"type":"friend","password":"p"},{"type":"code","code":"abc"}]}"#,
        )
        .unwrap_or(Request::Ping);
        assert!(
            matches!(new, Request::Unlock { proof: None, proofs: Some(ref p), .. } if p.len() == 2)
        );
        let r: Request = serde_json::from_str(
            r#"{"op":"request_unlock","target":{"type":"protection"},"steps":true}"#,
        )
        .unwrap_or(Request::Ping);
        assert!(matches!(r, Request::RequestUnlock { steps: true, .. }));
        // The steps reply.
        let reply = Reply::Unlock(UnlockInfo::Steps {
            open: false,
            open_until: None,
            held: false,
            steps: vec![
                UnlockStep {
                    step: LockStep {
                        kind: StepKind::Code,
                        done: false,
                        needs: Some(StepNeeds::Proof),
                        until: None,
                        length: Some(8),
                        wait_secs: None,
                    },
                    code: Some("abcdefgh".into()),
                    expires: Some(Timestamp::UNIX_EPOCH),
                },
                UnlockStep {
                    step: LockStep {
                        kind: StepKind::Friend,
                        done: true,
                        needs: None,
                        until: Some(Timestamp::UNIX_EPOCH),
                        length: None,
                        wait_secs: None,
                    },
                    code: None,
                    expires: None,
                },
            ],
        });
        let s = serde_json::to_string(&Response::ok(reply)).unwrap_or_default();
        assert_eq!(
            s,
            r#"{"result":"ok","reply":{"reply":"unlock","kind":"steps","open":false,"steps":[{"type":"code","done":false,"needs":"proof","length":8,"code":"abcdefgh","expires":"1970-01-01T00:00:00Z"},{"type":"friend","done":true,"until":"1970-01-01T00:00:00Z"}]}}"#
        );
        assert!(serde_json::from_str::<Response>(&s).is_ok());
    }

    #[test]
    fn network_requests_shape() {
        // Old clients still send a bare export.
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"export"}"#),
            Ok(Request::Export { password: None })
        ));
        let r = Request::SaveNetwork {
            key: "wifi:486f6d65".into(),
            label: "Home".into(),
            add_to: None,
        };
        assert_eq!(
            serde_json::to_string(&r).unwrap_or_default(),
            r#"{"op":"save_network","key":"wifi:486f6d65","label":"Home"}"#
        );
        let f: Request =
            serde_json::from_str(r#"{"op":"forget_network","id":"net-0123456789abcdef"}"#)
                .unwrap_or(Request::Ping);
        assert!(matches!(f, Request::ForgetNetwork { id } if id.0 == "net-0123456789abcdef"));
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"list_networks"}"#),
            Ok(Request::ListNetworks {
                rescan: false,
                saved_only: false
            })
        ));
        assert!(matches!(
            serde_json::from_str::<Request>(
                r#"{"op":"import","backup":{"format":"stillwater-backup","version":1,"exported_at":"2026-12-07T10:00:00Z","settings":{},"items":[]}}"#
            ),
            Ok(Request::Import {
                replace: false,
                password: None,
                skip_networks: false,
                ..
            })
        ));
    }
}

/// Messages between the daemon and the watcher (`/run/stillwater/watch.sock`).
pub mod watch {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Serialize};
    use stillwater_core::engine::ItemStatus;
    use stillwater_core::item::{ItemId, State};

    pub const WATCH_SOCKET: &str = "/run/stillwater/watch.sock";

    /// Everything the watcher needs to judge pages and windows.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct Snapshot {
        pub rev: u64,
        pub state: State,
        pub status: BTreeMap<ItemId, ItemStatus>,
        /// Bumped when website lists change on disk: reload them.
        #[serde(default)]
        pub presets_rev: u64,
        /// Items held back by a re-entry wait right now, and until when
        /// (the block page says when you may come back).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        pub reentry: BTreeMap<ItemId, jiff::Timestamp>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum ToWatch {
        Snapshot(Snapshot),
        /// Where to find the user's X display. `xauthority` is a copy the
        /// daemon made readable by the watcher.
        Display {
            display: String,
            xauthority: String,
        },
        NoDisplay,
        /// Answer to `WhoOwnsPort`.
        PortOwner {
            port: u16,
            pid: Option<i32>,
            /// Browser identity the daemon verified for that process.
            browser: Option<String>,
        },
        /// Answer to `StartSession`.
        SessionResult {
            fid: u64,
            ok: bool,
            message: String,
        },
    }

    /// One browser's extension as seen by the watcher.
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ExtensionReport {
        pub browser: String,
        /// Process id of the browser that owns the connection, if known.
        pub pid: Option<i32>,
        pub version: String,
        pub incognito_allowed: bool,
        /// `admin` when force-installed by policy.
        pub install_type: String,
        pub seconds_since_seen: u64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum FromWatch {
        /// Seconds of use to add to items' allowances.
        Usage {
            items: Vec<(ItemId, u64)>,
        },
        /// Seconds spent per site (`site:HOST`) or app (`app:CLASS`), for
        /// usage statistics.
        Activity {
            entries: Vec<(String, u64)>,
        },
        /// Close a window's process because a window rule matched.
        Close {
            pid: i32,
            item: ItemId,
            reason: String,
        },
        Extensions {
            list: Vec<ExtensionReport>,
        },
        /// Peer-attestation question: which process owns this local TCP port?
        WhoOwnsPort {
            port: u16,
        },
        /// A block page started a gentle prompt's wait.
        PromptOpened {
            item: ItemId,
        },
        /// A block page asked for a break.
        BreakAsked {
            item: ItemId,
        },
        /// Open a gentle-prompt session (answered with `SessionResult`).
        StartSession {
            fid: u64,
            item: ItemId,
            minutes: u32,
            intent: String,
        },
    }
}

/// Messages between the browser extension and the watcher (WebSocket,
/// `ws://127.0.0.1:47600`).
pub mod ext {
    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    pub const WS_PORT: u16 = 47600;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum FromExt {
        Hello {
            browser: String,
            version: String,
            #[serde(default)]
            incognito_allowed: bool,
            #[serde(default)]
            install_type: String,
        },
        /// An image to classify for the blur filter: base64 JPEG/PNG,
        /// already downsized by the extension.
        Image {
            req: u64,
            data: String,
        },
        /// Should this page be blocked?
        Check {
            req: u64,
            url: String,
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            channel: Option<String>,
        },
        /// The active tab of the focused browser window, sent every few
        /// seconds and on change; used for allowances.
        Active {
            url: Option<String>,
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            audible: bool,
            #[serde(default)]
            focused: bool,
            #[serde(default)]
            incognito_allowed: bool,
            /// The tab is in a private window.
            #[serde(default)]
            private: bool,
        },
        Pong {
            nonce: String,
        },
        /// A block page started a gentle prompt's wait.
        OpenPrompt {
            item: u64,
        },
        /// "Take a break" on a block page: the tray asks for the code.
        AskBreak {
            item: u64,
        },
        /// The prompt was answered: open a session.
        StartSession {
            req: u64,
            item: u64,
            minutes: u32,
            #[serde(default)]
            intent: String,
        },
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum ToExt {
        Verdict {
            req: u64,
            block: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            page: Option<BlockPage>,
        },
        /// Network rules to install (declarativeNetRequest dynamic rules).
        Rules {
            rev: u64,
            rules: Vec<Value>,
            fail_closed: bool,
        },
        /// Policy changed: re-check every open tab.
        Recheck,
        /// Content features for pages (doom-scroll packs, SafeSearch).
        Features {
            features: Value,
        },
        Ping {
            nonce: String,
        },
        /// Answer to `Image`.
        ImageVerdict {
            req: u64,
            verdict: super::vision::Verdict,
        },
        /// Answer to `StartSession`.
        SessionResult {
            req: u64,
            ok: bool,
            message: String,
        },
    }

    /// The gentle prompt part of a block page.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PromptPage {
        pub wait_secs: u32,
        pub ask_intent: bool,
        pub max_minutes: u32,
        /// Allowance left, if the item has a time allowance (`None` for
        /// an unlimited one).
        pub remaining_secs: Option<u64>,
        pub sessions_left: Option<u32>,
        /// Shortest intent accepted, in characters.
        #[serde(default)]
        pub min_intent_chars: u32,
        /// When the wait started (RFC 3339), if it has: the page counts
        /// down from there, so leaving and coming back keeps your place.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wait_started: Option<String>,
    }

    /// What the block page shows.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct BlockPage {
        pub item: u64,
        pub name: String,
        pub reminders: Vec<String>,
        pub until: Option<String>,
        /// Cover the page instead of replacing it.
        #[serde(default)]
        pub overlay: bool,
        /// Gentle prompt: the page asks your intent and opens a session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub prompt: Option<PromptPage>,
        /// Minutes per break, when the block allows breaks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub break_minutes: Option<u32>,
        /// Why it blocks, when there is something particular to say:
        /// `"reentry"` while a re-entry wait holds it back (`until` is
        /// when you may come back). Absent otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }
}

/// Messages between the watcher and stillwater-vision
/// (`/run/stillwater-vision/vision.sock`), one JSON object per line.
pub mod vision {
    use serde::{Deserialize, Serialize};
    use stillwater_core::item::ImageFilter;

    pub const VISION_SOCKET: &str = "/run/stillwater-vision/vision.sock";

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Verdict {
        /// Keep it blurred.
        Blur,
        /// Safe: show it.
        Show,
        /// The filter is off or paused (battery, budget): show it.
        Skip,
        /// Could not decide now (queue full, backend error): keep blurred,
        /// the extension may ask again later.
        Retry,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum ToVision {
        Configure { config: ImageFilter },
        Classify { id: u64, data: String },
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum FromVision {
        Result {
            id: u64,
            verdict: Verdict,
            score: Option<f32>,
            cached: bool,
        },
    }
}
