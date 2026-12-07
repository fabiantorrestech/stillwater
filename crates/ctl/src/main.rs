//! stillwaterctl — command-line control for Stillwater.

use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use jiff::{SignedDuration, Timestamp};
use stillwater_core::allowance::Allowance;
use stillwater_core::apps::AppPattern;
use stillwater_core::engine::ItemStatus;
use stillwater_core::item::{BlockItem, ItemId, ItemKind};
use stillwater_core::lock::{Lock, LockKind, StepKind, StepNeeds};
use stillwater_core::schedule::{Schedule, TimeRange, WeekSchedule};
use stillwater_core::web::WebPattern;
use stillwater_proto::{
    CTL_SOCKET, ItemView, LockTarget, Proof, Reply, Request, Response, UnlockInfo, UnlockStep,
};

#[derive(Debug, Parser)]
#[command(name = "stillwaterctl", version, about = "Control Stillwater, the focus blocker", long_about = TARGETS_HELP)]
struct Cli {
    /// Control socket path.
    #[arg(long, global = true, default_value = CTL_SOCKET)]
    socket: PathBuf,
    /// Print raw JSON replies.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

const TARGETS_HELP: &str = "Targets are websites (reddit.com, youtube.com/shorts, *.example.com, re:<regex>), \
apps (exe:NAME, flatpak:APP.ID, class:WMCLASS, title:TEXT, steam), keywords (kw:WORD), \
presets (preset:social) or YouTube channels (yt:@handle; yt+:@handle allows only the listed channels).";

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Show every item and whether it is blocking.
    Status,
    /// Show one item in full.
    Show {
        id: u64,
    },
    /// Block targets now, optionally for a limited time.
    Block {
        /// Websites, apps, keywords or presets (see --help).
        #[arg(required = true)]
        targets: Vec<String>,
        /// How long, e.g. 45m, 2h, 1d. Without it the rule stays until removed.
        #[arg(long = "for")]
        duration: Option<String>,
        #[arg(long)]
        name: Option<String>,
        /// none | until | code[:LEN] | cooldown:DURATION | friend | password | restart | schedule; add +hold to never open while the rule is in force. Repeat it or separate with commas to need several at once (`--lock friend,cooldown:30m,code:64`). Timed rules default to `until`.
        #[arg(long, value_delimiter = ',')]
        lock: Vec<String>,
        /// Allowed time before blocking, e.g. 30 (minutes), 45m, 2h. Per day
        /// unless --per says otherwise. `unlimited`: allowed with no time
        /// limit (with --prompt, every visit goes through the prompt).
        #[arg(long, conflicts_with = "rotate")]
        daily: Option<String>,
        /// The allowance period: day | week | month, or a rolling window of
        /// hours such as `3h` (that much use in any 3 hours).
        #[arg(long, requires = "daily")]
        per: Option<String>,
        /// Gentle prompt in front of an allowance (needs --daily, which may
        /// be `unlimited`):
        /// WAIT/MAX[/PER_DAY[/COOLDOWN]], e.g. 30s/15m/3/1h = wait 30 s, say
        /// why, then up to 15 min, 3 times a day, 1 h between visits. The
        /// cooldown is the re-entry wait (the longer of it and --reentry).
        #[arg(long, requires = "daily")]
        prompt: Option<String>,
        /// With --prompt: don't ask for an intent.
        #[arg(long, requires = "prompt")]
        no_intent: bool,
        /// Rotate ALLOWED/BLOCKED minutes, e.g. 50/10.
        #[arg(long)]
        rotate: Option<String>,
        /// The allowance (--daily or --rotate) only applies at these times,
        /// e.g. "mon-fri 13:00-17:00" (same words as --schedule; repeat to
        /// add more). The rest of the time the rule is in force it blocks
        /// the whole time. Without it: all of the rule's times.
        #[arg(long, value_name = "TIMES")]
        allow_during: Vec<String>,
        /// Only on these days and times, e.g. "mon-fri 09:00-17:00".
        #[arg(long)]
        schedule: Option<String>,
        /// A day off: the rule is not in force on this date (YYYY-MM-DD),
        /// whatever its schedule says. Repeat for several.
        #[arg(long, value_name = "DATE")]
        off: Vec<String>,
        /// A date with its own times instead of the schedule's:
        /// `2026-12-31@09:00-12:00,22:00-02:00`, or just the date for the
        /// whole day. Repeat for several. Without --schedule (and no
        /// --off), the rule is only in force on these dates.
        #[arg(long, value_name = "DATE[@RANGES]")]
        on: Vec<String>,
        /// "Monk mode": block every website except the targets.
        #[arg(long)]
        focus: bool,
        /// Pomodoro: WORK/BREAK minutes x ROUNDS, e.g. 25/5x4. Add /LONG@EVERY for long breaks (25/5x8/15@4) and +manual to start each round yourself (`start-round ID`).
        /// Blocked while working, free during breaks.
        #[arg(long, conflicts_with_all = ["schedule", "off", "on", "duration", "daily", "rotate"])]
        pomodoro: Option<String>,
        /// Cover blocked pages instead of replacing them with the block page.
        #[arg(long)]
        overlay: bool,
        /// What to do with blocked apps: auto | close | minimize.
        #[arg(long, value_parser = ["auto", "close", "minimize"])]
        apps: Option<String>,
        /// Turn the rule on by itself (it starts off): `signin/30m`,
        /// `mon-fri@09:00/2h`. Repeat for several.
        #[arg(long)]
        autostart: Vec<String>,
        /// Do Not Disturb (no desktop notifications) while it is in force.
        #[arg(long)]
        dnd: bool,
        /// Blur images while it is in force (image filter set to work only
        /// with rules).
        #[arg(long)]
        blur: bool,
        /// Breaks allowed while it is in force (even locked):
        /// MINUTES/PER_DAY[:CODE_CHARS][+EARN_EVERY], e.g. `5/3:40`, or
        /// `5/0:40+25` to earn one break per 25 minutes in force.
        #[arg(long)]
        breaks: Option<String>,
        /// With --focus: the apps listed are allowed too, and every other
        /// app's windows are minimised.
        #[arg(long, requires = "focus")]
        monk_apps: bool,
        /// Only in force on these saved networks (id or name; repeat for
        /// several). See `networks list`.
        #[arg(long = "only-on", conflicts_with = "except_on")]
        only_on: Vec<String>,
        /// In force everywhere except on these saved networks.
        #[arg(long = "except-on")]
        except_on: Vec<String>,
        /// With --only-on, hardcore: going offline (Wi-Fi off, cable
        /// out) doesn't end it; it holds until a different network is
        /// seen. Without it, being on no known network ends it.
        #[arg(long, requires = "only_on")]
        hold_offline: bool,
        /// Re-entry wait (needs an allowance): WAIT[+ADD][/day|/slots],
        /// e.g. `30m+15m/day` = after each visit, no way back in for
        /// 30 minutes, and each further visit that day adds 15 minutes.
        /// `/slots` counts per time slot of the schedule instead.
        #[arg(long)]
        reentry: Option<String>,
        /// Turn the rule back on at set times after you switch it off:
        /// DAYS@HH:MM[,HH:MM…], e.g. `daily@00:00`, `mon,wed@00:00,13:00`.
        #[arg(long, conflicts_with = "autostart")]
        reenable: Option<String>,
    },
    /// Set or remove a rule's re-entry wait: `reentry 3 30m+15m/day`,
    /// `reentry 3 off`. On a locked rule only a stricter wait works.
    Reentry {
        id: u64,
        /// WAIT[+ADD][/day|/slots] or off
        spec: String,
    },
    /// Turn a rule back on at set times after you switch it off:
    /// `reenable 3 daily@00:00`, `reenable 3 mon,wed@00:00,13:00`,
    /// `reenable 3 off`. On a locked rule only more times work.
    Reenable {
        id: u64,
        /// DAYS@HH:MM[,HH:MM…] or off
        spec: String,
    },
    /// Saved networks, for rules that depend on where you are.
    #[command(subcommand)]
    Networks(NetworksCmd),
    /// Set where a rule is in force: `where 3 anywhere`,
    /// `where 3 only Office`, `where 3 except Home "Home 5G"`. On a locked
    /// rule only changes that keep it in force in more places work.
    Where {
        id: u64,
        #[arg(value_parser = ["anywhere", "only", "except"])]
        mode: String,
        /// Saved networks (id or name).
        networks: Vec<String>,
        /// With `only`, hardcore: going offline doesn't end it (see
        /// `block --hold-offline`).
        #[arg(long)]
        hold_offline: bool,
    },
    /// Set a rule's schedule on one calendar date: `day 3 2026-12-25 off`
    /// (a day off), `day 3 2026-12-31 09:00-12:00,22:00-02:00` (these times
    /// instead), `day 3 2026-12-31 all` (the whole day) or
    /// `day 3 2026-12-25 routine` (back to the weekly schedule). On a
    /// locked rule only changes that block more work.
    Day {
        id: u64,
        /// YYYY-MM-DD
        date: String,
        /// off | all | routine | HH:MM-HH:MM[,HH:MM-HH:MM…]
        times: String,
    },
    /// Limit a rule's allowance to some times:
    /// `allow-during 3 "mon-fri 13:00-17:00"` (repeat the times to add
    /// more), or `allow-during 3 all` for all of the rule's times. On a
    /// locked rule only fewer times work.
    AllowDuring {
        id: u64,
        /// all | the same words as --schedule
        #[arg(required = true)]
        times: Vec<String>,
    },
    /// Website lists downloaded from the web: the complete adult list and
    /// your own (use them as `preset:NAME`).
    #[command(subcommand)]
    Lists(ListsCmd),
    /// Save all settings and rules to a file (or stdout). No secrets.
    Export {
        file: Option<std::path::PathBuf>,
        /// Include saved networks, encrypted with a backup password you
        /// type. Without it, rules that use networks will need them
        /// picked again after a restore.
        #[arg(long)]
        with_networks: bool,
    },
    /// Restore a backup made with `export`. Rules are added; with
    /// --replace, unlocked existing rules are removed first. A backup
    /// with networks asks for its password.
    ImportBackup {
        file: std::path::PathBuf,
        #[arg(long)]
        replace: bool,
        /// Restore without the saved networks (no password needed).
        #[arg(long)]
        skip_networks: bool,
    },
    /// Add every domain in a file (one per line, or hosts-file format) to an item.
    Import {
        id: u64,
        file: std::path::PathBuf,
    },
    /// Add targets to an item (always allowed).
    Add {
        id: u64,
        #[arg(required = true)]
        targets: Vec<String>,
    },
    /// Remove targets from an item (needs its lock open).
    Remove {
        id: u64,
        #[arg(required = true)]
        targets: Vec<String>,
    },
    /// Add exceptions to a blocker (needs its lock open).
    Allow {
        id: u64,
        #[arg(required = true)]
        targets: Vec<String>,
    },
    Enable {
        id: u64,
    },
    Disable {
        id: u64,
    },
    /// Gentle-prompt sessions: let yourself in through a rule's prompt.
    #[command(subcommand)]
    Session(SessionCmd),
    /// Time spent per site and app (usage statistics).
    Stats {
        /// How many days, today included.
        #[arg(long, default_value_t = 7)]
        days: u32,
        /// How many sites and apps to list.
        #[arg(long, default_value_t = 15)]
        top: usize,
        /// Delete all statistics.
        #[arg(long)]
        clear: bool,
    },
    /// Pomodoro started with +manual: begin the next focus round now.
    StartRound {
        id: u64,
    },
    Delete {
        id: u64,
    },
    /// Pause an item, e.g. `pause 3 10m` (needs its lock open).
    Pause {
        id: u64,
        duration: String,
    },
    /// Take a break from a rule that allows breaks (works while locked).
    Break {
        id: u64,
    },
    /// Add or strengthen a lock on an item; several kinds (all needed) as
    /// `lock 3 friend cooldown:30m code:64` or `lock 3 friend,cooldown:30m`.
    Lock {
        id: u64,
        #[arg(required = true, value_delimiter = ',')]
        spec: Vec<String>,
    },
    /// Open an item's lock (or `protection`).
    Unlock {
        target: String,
    },
    /// Close an item's lock (or `protection`) again.
    Relock {
        target: String,
    },
    /// Friend password management.
    #[command(subcommand)]
    Friend(FriendCmd),
    /// Disable every item (needs every lock open, or the friend master key).
    EmergencyStop {
        #[arg(long)]
        friend: bool,
    },
    /// Show or change global settings.
    #[command(subcommand)]
    Settings(SettingsCmd),
    /// Exit 0 if uninstalling is allowed now.
    CanUninstall,
    /// Nuclear mode: no admin rights (sudo, su, password prompts) for a while.
    #[command(subcommand)]
    Nuclear(NuclearCmd),
    /// Device block: keep the screen locked, keep you logged out, or keep
    /// the computer off for a while.
    #[command(subcommand)]
    Device(DeviceCmd),
    /// The AI image blur filter.
    ImageFilter {
        #[arg(long, conflicts_with = "off")]
        on: bool,
        #[arg(long)]
        off: bool,
        /// always | blocks (only while a rule made with --blur is in force)
        #[arg(long, value_parser = ["always", "blocks"])]
        when: Option<String>,
        /// local | openai-moderation | anthropic | openai | gemini | openrouter
        #[arg(long)]
        backend: Option<String>,
        /// Model for chat backends (default depends on the backend).
        #[arg(long)]
        model: Option<String>,
        /// Blur at or above this unsafe score, 1-100.
        #[arg(long)]
        threshold: Option<u8>,
        /// Classify on battery too (default: paused on battery).
        #[arg(long)]
        on_battery: Option<bool>,
        /// Most cloud requests a day (0 = no limit).
        #[arg(long)]
        daily_limit: Option<u32>,
        /// Ask for the API key and store it (root-only).
        #[arg(long)]
        set_key: bool,
        #[arg(long)]
        clear_key: bool,
    },
}

#[derive(Debug, Subcommand)]
enum NuclearCmd {
    /// Start, e.g. `nuclear start 2h`. The first time is a 5-minute trial.
    Start {
        duration: String,
        /// Also remove GRUB's recovery-mode entries.
        #[arg(long)]
        harden_boot: bool,
        /// Do not ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    Status,
    /// End early with the friend password.
    Release,
}

#[derive(Debug, Subcommand)]
enum DeviceCmd {
    /// Start, e.g. `device start lock 30m`. The first time is a 5-minute
    /// trial; at most 24 h. Can be extended but not shortened.
    Start {
        /// lock | logout | shutdown
        #[arg(value_parser = ["lock", "logout", "shutdown"])]
        action: String,
        duration: String,
        /// Do not ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    Status,
    /// End early with the friend password (works from a text console:
    /// Ctrl+Alt+F3).
    Release,
}

#[derive(Debug, Subcommand)]
enum FriendCmd {
    /// Set a password you choose (at least 17 characters).
    Set,
    /// Generate a random password of 32, 64 or 128 characters, shown once.
    Generate {
        #[arg(long, default_value_t = 32)]
        length: u16,
    },
    Status,
}

fn get_settings(c: &mut Client) -> Result<stillwater_core::item::Settings> {
    let Reply::Settings { settings } = c.call(&Request::GetSettings)? else {
        bail!("unexpected reply")
    };
    Ok(settings)
}

#[derive(Debug, Subcommand)]
enum SessionCmd {
    /// Wait out the prompt, then open a session: `session start 3 15m "reply to Sam"`.
    Start {
        id: u64,
        minutes: String,
        #[arg(default_value = "")]
        intent: String,
    },
    /// Close a session early.
    End { id: u64 },
}

#[derive(Debug, Subcommand)]
enum NetworksCmd {
    /// The current connection, Wi-Fi in range and the saved networks.
    List {
        /// Ask for a fresh Wi-Fi scan first.
        #[arg(long)]
        rescan: bool,
    },
    /// Save a network: KEY from `networks list`, or the current
    /// connection when left out. No password is ever asked or stored.
    Save {
        key: Option<String>,
        #[arg(long)]
        label: String,
    },
    /// Add the access points of a Wi-Fi network in range to a saved
    /// network with the same name (e.g. another room's router).
    AddAccessPoints {
        /// Saved network (id or name).
        network: String,
        key: Option<String>,
    },
    /// Give a saved network another name.
    Rename { network: String, label: String },
    /// Forget a saved network (refused while a locked rule needs it).
    Forget { network: String },
}

#[derive(Debug, Subcommand)]
enum ListsCmd {
    /// Show every list, its size and when it was last updated.
    Show,
    /// Add a list of your own (domains or hosts-file format, https only).
    /// Use it in a rule as `preset:custom-NAME`.
    Add { name: String, url: String },
    /// Remove one of your lists (needs the settings lock open).
    Remove { name: String },
    /// Download every list again now.
    Refresh,
}

#[derive(Debug, Subcommand)]
enum SettingsCmd {
    Show,
    /// Set one setting, e.g. `set safe_search true`.
    Set {
        key: String,
        value: String,
    },
    /// Lock the settings and uninstalling: none | until:DURATION | code[:LEN] | cooldown:DURATION | friend | password | restart; several (all needed) separated by spaces or commas.
    Protect {
        #[arg(required = true, value_delimiter = ',')]
        spec: Vec<String>,
    },
}

struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    json: bool,
}

impl Client {
    fn connect(path: &PathBuf, json: bool) -> Result<Self> {
        let s = UnixStream::connect(path).with_context(|| format!("cannot reach stillwaterd at {} — is it installed and running? (systemctl status stillwaterd)", path.display()))?;
        s.set_read_timeout(Some(Duration::from_secs(30)))?;
        Ok(Self {
            reader: BufReader::new(s.try_clone()?),
            writer: s,
            json,
        })
    }

    fn call(&mut self, req: &Request) -> Result<Reply> {
        let mut line = serde_json::to_vec(req)?;
        line.push(b'\n');
        self.writer.write_all(&line)?;
        let mut buf = String::new();
        self.reader.read_line(&mut buf)?;
        if self.json {
            println!("{}", buf.trim_end());
        }
        match serde_json::from_str::<Response>(&buf).context("bad reply from daemon")? {
            Response::Ok { reply } => Ok(reply),
            Response::Error { code, message } => bail!("{message} ({code:?})"),
        }
    }

    fn item(&mut self, id: u64) -> Result<ItemView> {
        match self.call(&Request::GetItem { id: ItemId(id) })? {
            Reply::Item(v) => Ok(v),
            r => bail!("unexpected reply {r:?}"),
        }
    }
}

enum Target {
    Web(WebPattern),
    App(AppPattern),
    Keyword(String),
    Preset(String),
    Channel(String),
    ChannelAllow(String),
}

fn parse_target(t: &str) -> Result<Target> {
    let lower = t.to_ascii_lowercase();
    if let Some(k) = t.strip_prefix("kw:") {
        return Ok(Target::Keyword(k.trim().to_owned()));
    }
    if let Some(p) = t.strip_prefix("preset:") {
        return Ok(Target::Preset(p.trim().to_owned()));
    }
    if let Some(c) = t.strip_prefix("yt+:") {
        return Ok(Target::ChannelAllow(c.trim().to_owned()));
    }
    if let Some(c) = t.strip_prefix("yt:") {
        return Ok(Target::Channel(c.trim().to_owned()));
    }
    if lower == "steam"
        || ["exe:", "app:", "flatpak:", "class:", "title:"]
            .iter()
            .any(|p| lower.starts_with(p))
    {
        return Ok(Target::App(AppPattern::parse(t)?));
    }
    Ok(Target::Web(WebPattern::parse(t)?))
}

fn apply_targets(
    item: &mut BlockItem,
    targets: &[String],
    add: bool,
    allowlist: bool,
) -> Result<()> {
    for t in targets {
        let tgt = parse_target(t)?;
        let w = &mut item.web;
        let changed = match (tgt, allowlist) {
            (Target::Web(p), true) => {
                if add {
                    w.allow.insert(p)
                } else {
                    w.allow.remove(&p)
                }
            }
            (Target::Web(p), false) => {
                if add {
                    w.block.insert(p)
                } else {
                    w.block.remove(&p)
                }
            }
            (Target::App(a), _) => {
                // On a focus item, apps are its app allowlist (Monk mode for apps).
                if add {
                    item.apps.insert(a)
                } else {
                    item.apps.remove(&a)
                }
            }
            (Target::Keyword(k), false) => {
                if add {
                    w.keywords.insert(k)
                } else {
                    w.keywords.remove(&k)
                }
            }
            (Target::Preset(p), false) => {
                if add {
                    w.presets.insert(p)
                } else {
                    w.presets.remove(&p)
                }
            }
            (Target::Channel(c), false) => {
                if add {
                    w.youtube_channels.insert(c)
                } else {
                    w.youtube_channels.remove(&c)
                }
            }
            (Target::ChannelAllow(c), false) => {
                if add {
                    w.youtube_allow.insert(c)
                } else {
                    w.youtube_allow.remove(&c)
                }
            }
            (_, true) => bail!("only websites can be allowed: {t}"),
        };
        if !changed {
            eprintln!(
                "note: {t} was {}",
                if add { "already there" } else { "not there" }
            );
        }
    }
    Ok(())
}

fn parse_pomodoro(s: &str) -> Result<stillwater_core::schedule::Cycle> {
    let bad = || {
        anyhow!(
            "--pomodoro wants WORK/BREAK[xROUNDS][/LONG@EVERY][+manual] minutes, e.g. 25/5x4 or 25/5x8/15@4+manual"
        )
    };
    let (s, manual) = s.strip_suffix("+manual").map_or((s, false), |s| (s, true));
    let (s, long) = match s.rsplit_once('@') {
        Some((head, every)) => {
            let (head, long) = head.rsplit_once('/').ok_or_else(bad)?;
            (
                head,
                Some((
                    long.trim().parse::<u32>().map_err(|_| bad())?,
                    every.trim().parse::<u32>().map_err(|_| bad())?,
                )),
            )
        }
        None => (s, None),
    };
    let (wb, rounds) = s.split_once('x').map_or((s, "4"), |(a, b)| (a, b));
    let (w, b) = wb.split_once('/').ok_or_else(bad)?;
    let c = stillwater_core::schedule::Cycle {
        start: Timestamp::now(),
        work_minutes: w.trim().parse().map_err(|_| bad())?,
        break_minutes: b.trim().parse().map_err(|_| bad())?,
        rounds: rounds.trim().parse().map_err(|_| bad())?,
        long_break_minutes: long.map_or(0, |l| l.0),
        long_every: long.map_or(0, |l| l.1),
        auto_start: !manual,
        started_rounds: u32::from(manual),
    };
    if c.work_minutes == 0
        || c.rounds == 0
        || c.rounds > 48
        || c.work_minutes > 600
        || c.break_minutes > 600
    {
        bail!("pomodoro: work 1-600 min, break 0-600 min, 1-48 rounds");
    }
    Ok(c)
}

/// Domains from a blocklist: plain lines or hosts-file lines; comments,
/// IPs and localhost names are skipped.
fn read_blocklist(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let mut words = line.split_whitespace();
        let Some(first) = words.next() else { continue };
        let is_ip = first.parse::<std::net::IpAddr>().is_ok();
        let candidates: Vec<&str> = if is_ip { words.collect() } else { vec![first] };
        for d in candidates {
            let d = d
                .trim_start_matches("*.")
                .trim_end_matches('.')
                .to_ascii_lowercase();
            if d.contains('.')
                && !d.starts_with("localhost")
                && d != "0.0.0.0"
                && !d.contains('/')
                && d.parse::<std::net::IpAddr>().is_err()
            {
                out.push(d);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn parse_duration(s: &str) -> Result<SignedDuration> {
    let d = humantime::parse_duration(s)
        .with_context(|| format!("not a duration: {s} (try 45m, 2h, 1d)"))?;
    SignedDuration::try_from(d).map_err(|e| anyhow!("{e}"))
}

/// One or several lock kinds (all needed to open it); `+hold` on any of
/// them makes the whole lock never open while the rule is in force.
fn parse_lock(specs: &[String], ends_at: Option<Timestamp>) -> Result<Option<Lock>> {
    let mut kinds = Vec::new();
    let mut hold = false;
    let mut none = false;
    for spec in specs.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let (spec, h) = spec
            .strip_suffix("+hold")
            .map_or((spec, false), |s| (s, true));
        hold |= h;
        match parse_lock_kind(spec, ends_at)? {
            Some(k) => kinds.push(k),
            None => none = true,
        }
    }
    if none {
        if !kinds.is_empty() {
            bail!("`none` can't be combined with other locks");
        }
        return Ok(None);
    }
    if kinds.is_empty() {
        bail!("no lock given");
    }
    let mut lock = Lock::with_kinds(kinds)?;
    lock.hold_while_active = hold;
    Ok(Some(lock))
}

/// One lock kind; `None` for `none`.
fn parse_lock_kind(spec: &str, ends_at: Option<Timestamp>) -> Result<Option<LockKind>> {
    let (kind, arg) = spec
        .split_once(':')
        .map_or((spec, None), |(k, a)| (k, Some(a)));
    let kind = match kind {
        "none" => return Ok(None),
        "until" => {
            let at = match arg {
                Some(a) => Timestamp::now().checked_add(parse_duration(a)?)?,
                None => ends_at
                    .ok_or_else(|| anyhow!("`until` needs a time: use --for, or until:DURATION"))?,
            };
            LockKind::Until { at }
        }
        "code" => LockKind::Code {
            length: arg.map(str::parse).transpose()?.unwrap_or(32),
        },
        "cooldown" => {
            let d = parse_duration(
                arg.ok_or_else(|| anyhow!("cooldown needs a duration, e.g. cooldown:30m"))?,
            )?;
            LockKind::Cooldown {
                wait_secs: d.as_secs().max(1) as u64,
                relock_secs: 3600,
            }
        }
        "friend" => LockKind::Friend,
        "restart" => LockKind::Restart,
        "schedule" => LockKind::OutsideSchedule,
        "password" => {
            let pw = prompt_secret("Lock password (at least 6 characters): ")?;
            if prompt_secret("Again: ")? != pw {
                bail!("the passwords differ");
            }
            LockKind::Password {
                phc: String::new(),
                new_password: Some(pw),
            }
        }
        other => bail!(
            "unknown lock {other:?}; use none, until, code[:LEN], cooldown:DURATION, friend, password, restart or schedule (add +hold to never open while the rule is in force; separate several with commas)"
        ),
    };
    Ok(Some(kind))
}

fn parse_autostart(s: &str) -> Result<stillwater_core::item::Autostart> {
    use stillwater_core::item::Autostart;
    let (when, len) = s.rsplit_once('/').ok_or_else(|| {
        anyhow!("--autostart wants WHEN/LENGTH, e.g. signin/30m, wake/30m or mon-fri@09:00/2h")
    })?;
    let minutes = u32::try_from(parse_duration(len)?.as_mins()).unwrap_or(0);
    if when == "signin" {
        return Ok(Autostart::SignIn { minutes });
    }
    if when == "wake" {
        return Ok(Autostart::Wake { minutes });
    }
    let (days, time) = when
        .split_once('@')
        .ok_or_else(|| anyhow!("--autostart wants DAYS@HH:MM, e.g. mon-fri@09:00"))?;
    let (h, m) = time
        .split_once(':')
        .ok_or_else(|| anyhow!("time must be HH:MM"))?;
    let (h, m): (u16, u16) = (h.parse()?, m.parse()?);
    if h > 23 || m > 59 {
        bail!("time must be HH:MM");
    }
    Ok(Autostart::Daily {
        time: h * 60 + m,
        days: parse_days(days)?
            .into_iter()
            .filter_map(|d| u8::try_from(d).ok())
            .collect(),
        minutes,
    })
}

/// `WAIT[+ADD][/day|/slots]` (e.g. `30m+15m/day`), or `off`.
fn parse_reentry(s: &str) -> Result<Option<stillwater_core::item::Reentry>> {
    use stillwater_core::item::{Reentry, ReentryReset};
    let s = s.trim();
    if s == "off" || s == "none" {
        return Ok(None);
    }
    let (times, reset) = match s.rsplit_once('/') {
        Some((t, "day")) => (t, ReentryReset::Day),
        Some((t, "slots" | "slot")) => (t, ReentryReset::Slots),
        Some((_, other)) => bail!("--reentry: /{other}? use /day or /slots"),
        None => (s, ReentryReset::Day),
    };
    let (wait, add) = times.split_once('+').unwrap_or((times, "0s"));
    let secs = |d: &str| -> Result<u32> {
        u32::try_from(parse_duration(d.trim())?.as_secs()).map_err(|_| anyhow!("{d}: too long"))
    };
    Ok(Some(Reentry {
        wait_secs: secs(wait)?,
        add_secs: secs(add)?,
        reset,
    }))
}

/// `DAYS@HH:MM[,HH:MM…]` (e.g. `daily@00:00`, `mon,wed@00:00,13:00`), or
/// `off`.
fn parse_reenable(s: &str) -> Result<Option<stillwater_core::item::Reenable>> {
    let s = s.trim();
    if s == "off" || s == "none" {
        return Ok(None);
    }
    let (days, times) = s
        .split_once('@')
        .ok_or_else(|| anyhow!("--reenable wants DAYS@HH:MM, e.g. daily@00:00"))?;
    let mut out = Vec::new();
    for t in times.split(',') {
        let (h, m) = t
            .trim()
            .split_once(':')
            .ok_or_else(|| anyhow!("{t}: times are HH:MM"))?;
        let (h, m): (u16, u16) = (h.parse()?, m.parse()?);
        if h > 23 || m > 59 {
            bail!("{t}: times are 00:00 to 23:59");
        }
        out.push(h * 60 + m);
    }
    let mut r = stillwater_core::item::Reenable {
        days: parse_days(days)?
            .into_iter()
            .filter_map(|d| u8::try_from(d).ok())
            .collect(),
        times: out,
    };
    r.normalize();
    Ok(Some(r))
}

/// Re-entry wait and turning back on, with where the wait stands.
fn print_return(v: &ItemView) {
    use std::fmt::Write as _;
    if let Some(r) = &v.item.reentry {
        let mut line = reentry_text(r);
        if let Some(info) = &v.reentry {
            let _ = write!(
                line,
                "; {} so far, next wait {}",
                info.entries_today,
                fmt_secs(u32::try_from(info.next_wait_secs).unwrap_or(u32::MAX))
            );
            if let Some(t) = info.blocked_until {
                let _ = write!(line, "; back in at {}", fmt_time(t));
            }
        }
        println!("    {line}");
    }
    if let Some(r) = &v.item.reenable {
        println!("    {}", reenable_text(r));
    }
}

/// A re-entry wait in words.
fn reentry_text(r: &stillwater_core::item::Reentry) -> String {
    let per = match r.reset {
        stillwater_core::item::ReentryReset::Day => "the day",
        stillwater_core::item::ReentryReset::Slots => "the time slot",
    };
    if r.add_secs > 0 {
        format!(
            "no re-entry for {} after each visit, +{} for each one before it in {per}",
            fmt_secs(r.wait_secs),
            fmt_secs(r.add_secs)
        )
    } else {
        format!("no re-entry for {} after each visit", fmt_secs(r.wait_secs))
    }
}

/// Turning back on, in words.
fn reenable_text(r: &stillwater_core::item::Reenable) -> String {
    const NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    let days = if r.days.len() == 7 {
        "daily".to_owned()
    } else {
        r.days
            .iter()
            .filter_map(|d| NAMES.get(usize::from(*d)).copied())
            .collect::<Vec<_>>()
            .join(",")
    };
    let times: Vec<String> = r
        .times
        .iter()
        .map(|t| format!("{:02}:{:02}", t / 60, t % 60))
        .collect();
    format!(
        "turned back on when switched off: {days} at {}",
        times.join(", ")
    )
}

fn parse_days(s: &str) -> Result<Vec<usize>> {
    const NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    let idx = |n: &str| {
        NAMES
            .iter()
            .position(|d| n.to_ascii_lowercase().starts_with(d))
            .ok_or_else(|| anyhow!("unknown day {n:?}"))
    };
    let mut out = Vec::new();
    for part in s.split(',') {
        match part {
            "daily" | "every" => out.extend(0..7),
            "weekdays" => out.extend(0..5),
            "weekends" => out.extend(5..7),
            p => match p.split_once('-') {
                Some((a, b)) => {
                    let (a, b) = (idx(a)?, idx(b)?);
                    let mut d = a;
                    loop {
                        out.push(d);
                        if d == b {
                            break;
                        }
                        d = (d + 1) % 7;
                    }
                }
                None => out.push(idx(p)?),
            },
        }
    }
    Ok(out)
}

/// "mon-fri 09:00-17:00,19:00-22:00" or "weekends" or "09:00-17:00".
fn parse_schedule(s: &str) -> Result<Schedule> {
    let mut days = (0..7).collect::<Vec<_>>();
    let mut ranges = vec![TimeRange::WHOLE_DAY];
    for word in s.split_whitespace() {
        if word.contains(':') {
            ranges = word.split(',').map(str::parse).collect::<Result<_, _>>()?;
        } else {
            days = parse_days(word)?;
        }
    }
    Ok(Schedule::Weekly(WeekSchedule::on_days(&days, &ranges)))
}

/// `--allow-during`: one or more `--schedule` specs merged into one set of
/// weekly times. `None` for none, or for `all` (all of the rule's times).
fn parse_allow_during(specs: &[String]) -> Result<Option<WeekSchedule>> {
    if specs.is_empty() || (specs.len() == 1 && specs[0].trim() == "all") {
        return Ok(None);
    }
    let mut out = WeekSchedule::default();
    for spec in specs {
        let Schedule::Weekly(w) = parse_schedule(spec)? else {
            bail!("{spec:?} is not a set of days and times");
        };
        for d in 0..7 {
            for r in w.day(d) {
                if !out.day(d).contains(r) {
                    out.day_mut(d).push(*r);
                }
            }
        }
    }
    Ok(Some(out))
}

fn parse_date(s: &str) -> Result<jiff::civil::Date> {
    s.trim()
        .parse()
        .map_err(|_| anyhow!("{s:?} is not a date; use YYYY-MM-DD, e.g. 2026-12-25"))
}

fn parse_ranges(s: &str) -> Result<Vec<TimeRange>> {
    Ok(s.split(',').map(str::parse).collect::<Result<_, _>>()?)
}

/// What `--on`/`day` set a date to: `None` = back to the routine.
fn parse_day_times(s: &str) -> Result<Option<Vec<TimeRange>>> {
    Ok(match s.trim() {
        "off" | "none" => Some(Vec::new()),
        "all" | "whole" => Some(vec![TimeRange::WHOLE_DAY]),
        "routine" | "default" => None,
        t => Some(parse_ranges(t)?),
    })
}

/// `--schedule`, `--off` and `--on` together. `None` when none is given.
fn schedule_with_dates(
    schedule: Option<&str>,
    off: &[String],
    on: &[String],
) -> Result<Option<Schedule>> {
    if off.is_empty() && on.is_empty() {
        return schedule.map(parse_schedule).transpose();
    }
    let mut week = match schedule {
        Some(s) => match parse_schedule(s)? {
            Schedule::Weekly(w) => w,
            _ => bail!("--off and --on need a weekly --schedule"),
        },
        // Only --on dates: a one-off. Otherwise all week, with days off.
        None if off.is_empty() => WeekSchedule::default(),
        None => WeekSchedule::on_days(&[0, 1, 2, 3, 4, 5, 6], &[TimeRange::WHOLE_DAY]),
    };
    for d in off {
        week.dates.insert(parse_date(d)?, Vec::new());
    }
    for spec in on {
        let (d, ranges) = match spec.split_once('@') {
            Some((d, r)) => (d, parse_ranges(r)?),
            None => (spec.as_str(), vec![TimeRange::WHOLE_DAY]),
        };
        if week.dates.insert(parse_date(d)?, ranges).is_some() {
            bail!("{d} is given twice");
        }
    }
    Ok(Some(Schedule::Weekly(week)))
}

/// A weekly schedule in a few words: days with the same times together,
/// then the listed dates.
fn schedule_lines(s: &Schedule) -> Vec<String> {
    let Schedule::Weekly(w) = s else {
        return Vec::new();
    };
    week_lines("schedule", w)
}

/// Weekly times in a few words, on lines starting with `label`.
fn week_lines(label: &str, w: &WeekSchedule) -> Vec<String> {
    const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let times = |r: &[TimeRange]| {
        if r.is_empty() {
            "off".to_owned()
        } else {
            r.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    let mut groups: Vec<(Vec<&str>, &[TimeRange])> = Vec::new();
    for (d, name) in NAMES.iter().enumerate() {
        let r = w.day(d);
        if r.is_empty() {
            continue;
        }
        match groups.iter_mut().find(|(_, g)| *g == r) {
            Some((names, _)) => names.push(name),
            None => groups.push((vec![name], r)),
        }
    }
    let routine = if groups.is_empty() {
        "only on the dates below".to_owned()
    } else {
        groups
            .iter()
            .map(|(names, r)| format!("{} {}", names.join(" "), times(r)))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let mut out = vec![format!("{label}: {routine}")];
    if !w.dates.is_empty() {
        out.push(format!(
            "{}: {}",
            if label == "schedule" {
                "dates".to_owned()
            } else {
                format!("{label}, dates")
            },
            w.dates
                .iter()
                .map(|(d, r)| format!("{} {} {}", d.strftime("%a"), d, times(r)))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    out
}

/// 24-hour clock, from the daemon's settings (12-hour until known).
static CLOCK_24H: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Private windows are allowed (with the extension running in them).
static PRIVATE_ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn fmt_time(t: Timestamp) -> String {
    let z = t.to_zoned(jiff::tz::TimeZone::system());
    let today = jiff::Zoned::now().date();
    let time =
        stillwater_core::item::time_pattern(CLOCK_24H.load(std::sync::atomic::Ordering::Relaxed));
    if z.date() == today {
        z.strftime(time).to_string()
    } else {
        z.strftime(&format!("%a %d %b {time}")).to_string()
    }
}

fn fmt_status(s: &ItemStatus) -> String {
    match s {
        ItemStatus::Disabled => "off".into(),
        ItemStatus::Finished => "finished".into(),
        ItemStatus::Paused { until } => format!("paused until {}", fmt_time(*until)),
        ItemStatus::Scheduled {
            starts_in_minutes: Some(m),
        } => format!("starts in {}", fmt_minutes(*m)),
        ItemStatus::Scheduled {
            starts_in_minutes: None,
        } => "not scheduled".into(),
        ItemStatus::Allowed { remaining_secs } => format!(
            "allowed, {} left",
            fmt_minutes((*remaining_secs / 60) as usize)
        ),
        ItemStatus::Unlimited => "allowed, no time limit".into(),
        ItemStatus::Blocking { until: Some(t) } => format!("BLOCKING until {}", fmt_time(*t)),
        ItemStatus::Blocking { until: None } => "BLOCKING".into(),
        ItemStatus::Elsewhere => "not here (not in force on this network)".into(),
        ItemStatus::Gated {
            remaining_secs,
            sessions_left,
            ..
        } => {
            let mut parts = vec!["behind a gentle prompt".to_owned()];
            if let Some(r) = remaining_secs {
                parts.push(format!("{} allowed", fmt_minutes((*r / 60) as usize)));
            }
            if let Some(n) = sessions_left {
                parts.push(format!("{n} visits left today"));
            }
            parts.join(", ")
        }
    }
}

fn fmt_minutes(m: usize) -> String {
    if m >= 60 {
        format!("{}h{:02}m", m / 60, m % 60)
    } else {
        format!("{m}m")
    }
}

fn summary(i: &BlockItem) -> String {
    let mut parts: Vec<String> = Vec::new();
    let w = &i.web;
    if i.kind == ItemKind::Focus {
        parts.push(format!(
            "all websites except {}",
            join(w.allow.iter().map(ToString::to_string))
        ));
    } else {
        parts.extend(w.block.iter().map(ToString::to_string));
        parts.extend(w.keywords.iter().map(|k| format!("kw:{k}")));
        parts.extend(w.presets.iter().map(|p| format!("preset:{p}")));
        parts.extend(w.youtube_channels.iter().map(|c| format!("yt:{c}")));
        parts.extend(w.youtube_allow.iter().map(|c| format!("yt+:{c}")));
    }
    parts.extend(i.apps.iter().map(ToString::to_string));
    join(parts.into_iter())
}

fn join(it: impl Iterator<Item = String>) -> String {
    let v: Vec<String> = it.collect();
    if v.is_empty() {
        "(nothing)".into()
    } else {
        v.join(", ")
    }
}

fn lock_kind_text(k: &LockKind) -> String {
    match k {
        LockKind::Code { length } => format!("code ({length} characters)"),
        LockKind::Cooldown { wait_secs, .. } => {
            format!("cooldown ({})", fmt_minutes((*wait_secs / 60) as usize))
        }
        LockKind::Until { at } => format!("until {}", fmt_time(*at)),
        LockKind::Friend => "friend password".into(),
        LockKind::Restart => "restart the computer".into(),
        LockKind::OutsideSchedule => "only outside its schedule".into(),
        LockKind::Password { .. } => "your password".into(),
    }
}

fn lock_text(l: Option<&Lock>) -> String {
    let text: String = match l {
        None => "none".into(),
        Some(l) if l.is_combined() => format!(
            "all of: {}",
            l.kinds
                .iter()
                .map(lock_kind_text)
                .collect::<Vec<_>>()
                .join(" + ")
        ),
        Some(l) => l.kinds.iter().map(lock_kind_text).collect::<String>(),
    };
    if l.is_some_and(|l| l.hold_while_active) {
        format!("{text}, never while in force")
    } else {
        text
    }
}

fn print_cycle_and_autostart(v: &ItemView) {
    let i = &v.item;
    if let Some(c) = &v.cycle {
        let left = c.left_secs.max(0);
        match c.phase.as_str() {
            "waiting" => println!(
                "    pomodoro: break over, round {} of {} waits for `stillwaterctl start-round {}`",
                c.round, c.rounds, i.id
            ),
            p => println!(
                "    pomodoro: round {} of {}, {} {}:{:02} left",
                c.round,
                c.rounds,
                if p == "work" { "focus" } else { "break" },
                left / 60,
                left % 60
            ),
        }
    }
    for a in &i.autostart {
        use stillwater_core::item::Autostart;
        let len = fmt_minutes(a.minutes() as usize);
        match a {
            Autostart::SignIn { .. } => println!("    autostart: at sign-in, for {len}"),
            Autostart::Wake { .. } => println!("    autostart: after sleep, for {len}"),
            Autostart::Daily { time, days, .. } => {
                const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
                let d: Vec<&str> = days
                    .iter()
                    .filter_map(|d| NAMES.get(usize::from(*d)).copied())
                    .collect();
                println!(
                    "    autostart: {} at {:02}:{:02}, for {len}",
                    d.join(" "),
                    time / 60,
                    time % 60
                );
            }
            Autostart::Once { at, .. } => {
                println!("    autostart: once at {}, for {len}", fmt_time(*at));
            }
        }
    }
}

/// The allowance line of `show` (none for "blocked the whole time" or a
/// rotating allowance, which the summary line already describes).
fn allowance_line(v: &ItemView) -> Option<String> {
    let used = fmt_minutes((v.used_secs / 60) as usize);
    match &v.item.allowance {
        Allowance::Unlimited => Some(format!(
            "unlimited{}",
            if v.item.prompt.is_some() {
                " (every visit goes through the gentle prompt)"
            } else {
                " (nothing is blocked)"
            }
        )),
        Allowance::Daily { minutes, period } => Some(format!(
            "{used} used of {} per {}",
            fmt_minutes(*minutes as usize),
            period.noun()
        )),
        Allowance::Rolling { minutes, hours } => Some(format!(
            "{used} used of {} in any {hours} hours",
            fmt_minutes(*minutes as usize),
        )),
        Allowance::None | Allowance::Rotate { .. } => None,
    }
}

fn print_view(v: &ItemView) {
    let i = &v.item;
    println!(
        "[{}] {}{} — {}\n    {}\n    lock: {}{}",
        i.id,
        i.name,
        if i.kind == ItemKind::Focus {
            " (focus)"
        } else {
            ""
        },
        fmt_status(&v.status),
        summary(i),
        lock_text(i.lock.as_ref()),
        if v.locked {
            " (closed)"
        } else if i.lock.is_some() {
            " (open)"
        } else {
            ""
        },
    );
    for line in schedule_lines(&i.schedule) {
        println!("    {line}");
    }
    print_cycle_and_autostart(v);
    print_places(v);
    let mut how = Vec::new();
    if i.web_action == stillwater_core::item::WebAction::Overlay {
        how.push("pages covered by an overlay");
    }
    match i.app_action {
        stillwater_core::item::AppAction::Close => how.push("apps closed"),
        stillwater_core::item::AppAction::Minimize => how.push("apps minimised"),
        stillwater_core::item::AppAction::Auto => {}
    }
    if !how.is_empty() {
        println!("    {}", how.join(", "));
    }
    if let Some(a) = allowance_line(v) {
        println!("    allowance: {a}");
    }
    if let Some(w) = &i.allowance_during {
        for line in week_lines("allowance only", w) {
            println!("    {line}");
        }
    }
    if let Some(b) = &i.breaks {
        println!(
            "    breaks: {} min, {} a day{}{}",
            b.minutes,
            b.per_day,
            if b.earn_every > 0 {
                format!(" + 1 per {} min in force", b.earn_every)
            } else {
                String::new()
            },
            if b.code_chars > 0 {
                format!(", after typing a {}-character code", b.code_chars)
            } else {
                String::new()
            }
        );
    }
    if let Some(p) = &i.prompt {
        println!(
            "    gentle prompt: wait {}, up to {} per visit{}{}",
            fmt_secs(p.wait_secs),
            fmt_minutes(p.max_minutes as usize),
            if p.per_day > 0 {
                format!(", {} a day", p.per_day)
            } else {
                String::new()
            },
            if p.ask_intent {
                ", asks your intent"
            } else {
                ""
            }
        );
    }
    print_return(v);
    if let Some(s) = &v.session {
        println!(
            "    session open until {}{}",
            fmt_time(s.until),
            if s.intent.is_empty() {
                String::new()
            } else {
                format!(" — “{}”", s.intent)
            }
        );
    }
}

fn print_places(v: &ItemView) {
    use stillwater_core::place::{PlaceMode, PlaceReason};
    let Some(p) = &v.places else { return };
    let names: Vec<String> = p
        .networks
        .iter()
        .map(|n| {
            if n.name.is_empty() || n.name == n.label {
                n.label.clone()
            } else {
                format!("{} ({})", n.label, n.name)
            }
        })
        .collect();
    let where_ = match (p.mode, p.needs_networks) {
        (_, true) => "everywhere until you pick its networks again".to_owned(),
        (PlaceMode::Only, _) if v.item.places.hold_offline => format!(
            "only on {} (hardcore: going offline doesn't end it)",
            names.join(", ")
        ),
        (PlaceMode::Only, _) => format!("only on {}", names.join(", ")),
        (PlaceMode::Except, _) => format!("everywhere except on {}", names.join(", ")),
        (PlaceMode::Anywhere, _) => "everywhere".to_owned(),
    };
    let why = match p.reason {
        PlaceReason::Anywhere | PlaceReason::NeedsNetworks => "",
        PlaceReason::OnListed => " — on one of them now",
        PlaceReason::NotOnListed => " — not on one of them now",
        PlaceReason::HeldLastNetwork => {
            " — network unknown; held because the last one was listed and it is locked"
        }
        PlaceReason::Unknown => " — network unknown",
        PlaceReason::OnExcepted => " — on an excepted network now",
        PlaceReason::NotOnExcepted => " — not on an excepted network",
    };
    println!("    where: {where_}{why}");
}

fn networks(c: &mut Client, rescan: bool) -> Result<stillwater_proto::NetworksView> {
    let Reply::Networks(v) = c.call(&Request::ListNetworks {
        rescan,
        saved_only: false,
    })?
    else {
        bail!("unexpected reply")
    };
    Ok(v)
}

/// A saved network by id or (case-insensitive) name.
fn resolve_network(
    saved: &[stillwater_proto::SavedNetworkView],
    what: &str,
) -> Result<stillwater_core::place::NetworkId> {
    if let Some(n) = saved.iter().find(|n| n.id.0 == what) {
        return Ok(n.id.clone());
    }
    let hits: Vec<_> = saved
        .iter()
        .filter(|n| n.label.eq_ignore_ascii_case(what))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => bail!("no saved network {what:?}; see `stillwaterctl networks list`"),
        _ => bail!("several saved networks are called {what:?}; use the id"),
    }
}

fn places_from(
    c: &mut Client,
    mode: stillwater_core::place::PlaceMode,
    names: &[String],
    hold_offline: bool,
) -> Result<stillwater_core::place::Places> {
    use stillwater_core::place::{PlaceMode, Places};
    if mode == PlaceMode::Anywhere {
        return Ok(Places::default());
    }
    if names.is_empty() {
        bail!("name at least one saved network");
    }
    let saved = networks(c, false)?.saved;
    Ok(Places {
        mode,
        networks: names
            .iter()
            .map(|n| resolve_network(&saved, n))
            .collect::<Result<_>>()?,
        needs_networks: false,
        hold_offline,
    })
}

/// The key of the current connection that can be saved.
fn current_key(v: &stillwater_proto::NetworksView) -> Result<String> {
    v.current
        .iter()
        .find(|c| c.can_save)
        .map(|c| c.key.clone())
        .ok_or_else(|| {
            anyhow!(
                "not connected to a network that can be identified; give a KEY from `networks list`"
            )
        })
}

fn print_networks(v: &stillwater_proto::NetworksView) {
    use stillwater_proto::NetworkKind;
    let st = &v.status;
    println!(
        "Network: {}",
        if st.confirmed {
            "identified"
        } else if st.connections.is_empty() {
            "not connected (or unknown)"
        } else {
            "not sure"
        }
    );
    if let Some(e) = &st.error {
        println!("  detection problem: {e}");
    }
    let saved_label = |id: &Option<stillwater_core::place::NetworkId>| {
        id.as_ref()
            .and_then(|id| v.saved.iter().find(|s| &s.id == id))
            .map(|s| s.label.clone())
    };
    let show = |c: &stillwater_proto::NetworkCandidate| {
        let what = match c.kind {
            NetworkKind::Wifi => format!(
                "Wi-Fi {:?}{}, {} access point{}",
                c.name,
                c.signal.map(|s| format!(" ({s}%)")).unwrap_or_default(),
                c.bssids.len(),
                if c.bssids.len() == 1 { "" } else { "s" }
            ),
            NetworkKind::Wired => format!(
                "{} — gateway {} on {}",
                c.name,
                c.gateway_ip.as_deref().unwrap_or("?"),
                c.subnet.as_deref().unwrap_or("?")
            ),
        };
        let saved = match (saved_label(&c.saved_as), saved_label(&c.partly_saved_as)) {
            (Some(l), _) => format!(" [saved as {l}]"),
            (None, Some(l)) => {
                format!(" [new access point of {l}: `networks add-access-points {l:?}`]")
            }
            _ if !c.can_save => " [cannot be identified yet]".into(),
            _ => String::new(),
        };
        println!("  {what}{saved}\n      key: {}", c.key);
    };
    println!("Connected:");
    if v.current.is_empty() {
        println!("  nothing");
    }
    v.current.iter().for_each(show);
    if !v.nearby.is_empty() {
        println!("In range:");
        v.nearby.iter().for_each(show);
    }
    println!("Saved:");
    if v.saved.is_empty() {
        println!("  none yet — `stillwaterctl networks save --label Home` saves the current one");
    }
    for n in &v.saved {
        let what = match n.kind {
            NetworkKind::Wifi => format!(
                "Wi-Fi {:?}, {} access point{}",
                n.ssid.as_deref().unwrap_or(""),
                n.bssids.len(),
                if n.bssids.len() == 1 { "" } else { "s" }
            ),
            NetworkKind::Wired => format!(
                "wired, gateway {} on {}",
                n.gateway_ip.as_deref().unwrap_or("?"),
                n.subnet.as_deref().unwrap_or("?")
            ),
        };
        println!(
            "  {} — {}{}{}\n      id: {}",
            n.label,
            what,
            if n.here { " [here now]" } else { "" },
            if n.used_by.is_empty() {
                String::new()
            } else {
                format!(
                    " [used by {}]",
                    n.used_by
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
            n.id
        );
    }
}

fn fmt_secs(s: u32) -> String {
    match s {
        s if s >= 86400 && s % 86400 == 0 => format!("{}d", s / 86400),
        s if s >= 3600 && s % 3600 == 0 => format!("{}h", s / 3600),
        s if s >= 60 && s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// "30" (minutes), "45m", "2h".
fn parse_minutes(s: &str) -> Result<u32> {
    if let Ok(m) = s.parse::<u32>() {
        return Ok(m);
    }
    let d = parse_duration(s)?;
    u32::try_from(d.as_secs() / 60).map_err(|e| anyhow!("{e}"))
}

/// `--daily AMOUNT [--per PERIOD]`: minutes or a duration per day, week or
/// month, in a rolling window of hours (`3h`), or `unlimited`.
fn parse_allowance(amount: &str, per: Option<&str>) -> Result<Allowance> {
    use stillwater_core::allowance::Period;
    if amount.eq_ignore_ascii_case("unlimited") {
        if per.is_some() {
            bail!("--per does not go with --daily unlimited");
        }
        return Ok(Allowance::Unlimited);
    }
    let minutes = parse_minutes(amount)?;
    Ok(match per {
        None | Some("day") => Allowance::Daily {
            minutes,
            period: Period::Day,
        },
        Some("week") => Allowance::Daily {
            minutes,
            period: Period::Week,
        },
        Some("month") => Allowance::Daily {
            minutes,
            period: Period::Month,
        },
        Some(h) => Allowance::Rolling {
            minutes,
            hours: h
                .strip_suffix('h')
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| anyhow!("--per: day, week, month or hours such as 3h"))?,
        },
    })
}

/// WAIT/MAX[/PER_DAY[/COOLDOWN]], e.g. 30s/15m/3/1h. The cooldown is
/// left in the prompt; [`fold_prompt_cooldown`] turns it into the re-entry
/// wait.
fn parse_prompt(s: &str, ask_intent: bool) -> Result<stillwater_core::item::Prompt> {
    let parts: Vec<&str> = s.split('/').collect();
    if !(2..=4).contains(&parts.len()) {
        bail!("--prompt wants WAIT/MAX[/PER_DAY[/COOLDOWN]], e.g. 30s/15m/3/1h");
    }
    let wait = u32::try_from(parse_duration(parts[0])?.as_secs()).map_err(|e| anyhow!("{e}"))?;
    Ok(stillwater_core::item::Prompt {
        wait_secs: wait,
        ask_intent,
        max_minutes: parse_minutes(parts[1])?,
        per_day: parts.get(2).map(|n| n.parse()).transpose()?.unwrap_or(0),
        cooldown_secs: parts
            .get(3)
            .map(|d| parse_duration(d).map(|d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX)))
            .transpose()?
            .unwrap_or(0),
    })
}

/// A `--prompt` cooldown (its 4th field) becomes the rule's re-entry wait,
/// the longer of the two if `--reentry` was given too. Returns a note to
/// show when it did.
fn fold_prompt_cooldown(item: &mut BlockItem) -> Option<String> {
    let cooldown = item.prompt.as_ref().map_or(0, |p| p.cooldown_secs);
    if !item.fold_prompt_cooldown() || cooldown == 0 {
        return None;
    }
    Some(match &item.reentry {
        Some(r) => format!(
            "note: the prompt's {} between visits is the rule's re-entry wait: {}",
            fmt_secs(cooldown),
            reentry_text(r)
        ),
        None => format!(
            "note: the prompt's {} between visits does nothing without an allowance",
            fmt_secs(cooldown)
        ),
    })
}

fn target_of(s: &str) -> Result<LockTarget> {
    if s == "protection" {
        Ok(LockTarget::Protection)
    } else {
        Ok(LockTarget::Item(ItemId(
            s.parse().context("expected an item id or `protection`")?,
        )))
    }
}

/// `5/3`, `5/3:40` or `5/1:40+25`: minutes per break, breaks a day, code
/// length, and one more break earned per that many minutes in force.
fn parse_breaks(s: &str) -> Result<stillwater_core::item::BreakRule> {
    let (s, earn) = s.split_once('+').unwrap_or((s, "0"));
    let (main, code) = s.split_once(':').unwrap_or((s, "0"));
    let (m, n) = main
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("--breaks: MINUTES/PER_DAY[:CODE_CHARS], e.g. 5/3:40"))?;
    Ok(stillwater_core::item::BreakRule {
        minutes: m.trim_end_matches('m').parse()?,
        per_day: n.parse()?,
        code_chars: code.parse()?,
        earn_every: earn.trim_end_matches('m').parse()?,
    })
}

fn prompt_secret(prompt: &str) -> Result<String> {
    if std::io::stdin().is_terminal() {
        Ok(rpassword::prompt_password(prompt)?)
    } else {
        let mut s = String::new();
        std::io::stdin().read_line(&mut s)?;
        Ok(s.trim_end_matches(['\r', '\n']).to_owned())
    }
}

fn prompt_line(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_owned())
}

fn update(c: &mut Client, id: u64, f: impl FnOnce(&mut BlockItem) -> Result<()>) -> Result<()> {
    let mut item = c.item(id)?.item;
    f(&mut item)?;
    c.call(&Request::UpdateItem { item })?;
    Ok(())
}

/// One step of opening a lock, in words.
fn step_text(s: &UnlockStep) -> String {
    let st = &s.step;
    let name = match st.kind {
        StepKind::Code => format!("random code ({} characters)", st.length.unwrap_or(0)),
        StepKind::Cooldown => format!(
            "cooldown ({})",
            fmt_minutes((st.wait_secs.unwrap_or(0) / 60) as usize)
        ),
        StepKind::Until => "locked until a time".into(),
        StepKind::Friend => "friend password".into(),
        StepKind::Restart => "restart the computer".into(),
        StepKind::OutsideSchedule => "only outside its schedule".into(),
        StepKind::Password => "your password".into(),
    };
    let state = if st.done {
        match (st.kind.takes_proof(), st.until) {
            (true, Some(t)) => format!("done (counts until {})", fmt_time(t)),
            (false, Some(t)) => format!("done (until {})", fmt_time(t)),
            (_, None) => "done".into(),
        }
    } else {
        match st.needs {
            Some(StepNeeds::Proof) => "to type".into(),
            Some(StepNeeds::Start) => "not started".into(),
            Some(StepNeeds::Wait) => match st.until {
                Some(t) => format!("wait until {}", fmt_time(t)),
                None => "wait".into(),
            },
            Some(StepNeeds::Restart) => "restart, then try again".into(),
            Some(StepNeeds::OutsideSchedule) => "after its schedule is over".into(),
            None => "not done".into(),
        }
    };
    format!("{name}: {state}")
}

fn print_open(until: Option<Timestamp>) {
    match until {
        Some(t) => println!("Unlocked until {}.", fmt_time(t)),
        None => println!("This lock is open."),
    }
}

/// Walk through every step of opening a lock: show the waits, show a code
/// to type, ask for passwords, then give them all at once.
fn unlock(c: &mut Client, target: LockTarget) -> Result<()> {
    let Reply::Unlock(UnlockInfo::Steps {
        open,
        open_until,
        held,
        steps,
    }) = c.call(&Request::RequestUnlock {
        target,
        steps: true,
    })?
    else {
        bail!("unexpected reply; is the daemon up to date?")
    };
    if open {
        print_open(open_until);
        return Ok(());
    }
    if held {
        println!("Locked while this rule is in force. Try again once its schedule is over.");
        return Ok(());
    }
    if steps.len() > 1 {
        println!("This lock opens when all of these are done at the same time:");
    }
    for s in &steps {
        println!("  - {}", step_text(s));
    }
    let mut proofs = Vec::new();
    for s in steps
        .iter()
        .filter(|s| !s.step.done && s.step.needs == Some(StepNeeds::Proof))
    {
        match s.step.kind {
            StepKind::Code => {
                if let Some(code) = &s.code {
                    eprintln!(
                        "Type this code exactly (valid until {}):\n\n{}\n",
                        s.expires.map_or_else(String::new, fmt_time),
                        spaced(code)
                    );
                    let answer = prompt_line("code> ")?.replace(' ', "");
                    proofs.push(Proof::Code { code: answer });
                }
            }
            StepKind::Friend => {
                let password = prompt_secret("Friend password (ask your friend to type it): ")?;
                proofs.push(Proof::Friend { password });
            }
            StepKind::Password => {
                let password = prompt_secret("Lock password: ")?;
                proofs.push(Proof::Password { password });
            }
            _ => {}
        }
    }
    if proofs.is_empty() {
        println!("Locked. Come back once the steps above are done, and run this again.");
        return Ok(());
    }
    let Reply::Unlock(UnlockInfo::Steps {
        open,
        open_until,
        steps,
        ..
    }) = c.call(&Request::Unlock {
        target,
        proof: None,
        proofs: Some(proofs),
    })?
    else {
        bail!("unexpected reply")
    };
    if open {
        print_open(open_until);
        return Ok(());
    }
    println!("Not open yet. Still to do:");
    for s in steps.iter().filter(|s| !s.step.done) {
        println!("  - {}", step_text(s));
    }
    println!(
        "What you typed counts for {} minutes; run this again once the rest is done.",
        stillwater_core::lock::STEP_WINDOW_SECS / 60
    );
    Ok(())
}

/// Groups of 4 make long codes easier to read but are still typed without spaces.
fn spaced(code: &str) -> String {
    code.chars()
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

#[allow(clippy::too_many_lines)]
fn run() -> Result<()> {
    let cli = Cli::parse();
    let mut c = Client::connect(&cli.socket, cli.json)?;
    if !cli.json
        && let Ok(Reply::Settings { settings }) = c.call(&Request::GetSettings)
    {
        CLOCK_24H.store(settings.clock_24h, std::sync::atomic::Ordering::Relaxed);
        PRIVATE_ALLOWED.store(
            settings.private_windows != stillwater_core::item::PrivateWindows::Disabled,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    match cli.cmd {
        Cmd::Status => {
            let Reply::Status(s) = c.call(&Request::Status)? else {
                bail!("unexpected reply")
            };
            if !cli.json {
                if s.items.is_empty() {
                    println!("No rules. Try: stillwaterctl block reddit.com --for 1h");
                }
                for v in &s.items {
                    print_view(v);
                }
                println!(
                    "\n{} hosts entries • friend password {}",
                    s.hosts_entries,
                    if s.friend_password_set {
                        "set"
                    } else {
                        "not set"
                    }
                );
                if s.network.checked {
                    let here: Vec<&str> = s.network.here.iter().map(|n| n.label.as_str()).collect();
                    println!(
                        "network: {}",
                        match (s.network.confirmed, here.is_empty()) {
                            (_, false) => format!("on {}", here.join(", ")),
                            (true, true) => "not a saved network".to_owned(),
                            (false, true) => "unknown (not connected, or not sure)".to_owned(),
                        }
                    );
                }
                if let Some(t) = s.nuclear_until {
                    println!("NUCLEAR MODE: no admin rights until {}", fmt_time(t));
                }
                if !s.watcher_connected {
                    println!(
                        "watcher not connected: window rules, allowances and browser extensions are off"
                    );
                } else if s.extensions.is_empty() {
                    println!("no browser extension connected");
                }
                for e in &s.extensions {
                    println!(
                        "extension: {} v{} ({}{}){}",
                        e.browser,
                        e.version,
                        if e.install_type.is_empty() {
                            "unknown install"
                        } else {
                            &e.install_type
                        },
                        if !PRIVATE_ALLOWED.load(std::sync::atomic::Ordering::Relaxed) {
                            ", private windows turned off"
                        } else if e.incognito_allowed {
                            ", private windows ok"
                        } else {
                            ", NOT allowed in private windows"
                        },
                        if e.pid.is_none() { " [unverified]" } else { "" }
                    );
                }
            }
        }
        Cmd::Show { id } => {
            let v = c.item(id)?;
            if !cli.json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            }
        }
        Cmd::Block {
            targets,
            duration,
            name,
            lock,
            daily,
            per,
            prompt,
            no_intent,
            rotate,
            allow_during,
            schedule,
            off,
            on,
            focus,
            pomodoro,
            overlay,
            apps,
            autostart,
            dnd,
            blur,
            breaks,
            monk_apps,
            only_on,
            except_on,
            hold_offline,
            reentry,
            reenable,
        } => {
            let mut item = BlockItem::new(ItemId(0), name.unwrap_or_else(|| targets.join(", ")));
            if overlay {
                item.web_action = stillwater_core::item::WebAction::Overlay;
            }
            item.app_action = match apps.as_deref() {
                Some("close") => stillwater_core::item::AppAction::Close,
                Some("minimize") => stillwater_core::item::AppAction::Minimize,
                _ => stillwater_core::item::AppAction::Auto,
            };
            if focus {
                item.kind = ItemKind::Focus;
                apply_targets(&mut item, &targets, true, true)?;
            } else {
                apply_targets(&mut item, &targets, true, false)?;
            }
            if let Some(d) = &duration {
                item.ends_at = Some(Timestamp::now().checked_add(parse_duration(d)?)?);
            }
            if let Some(m) = daily {
                item.allowance = parse_allowance(&m, per.as_deref())?;
            }
            if let Some(p) = prompt {
                item.prompt = Some(parse_prompt(&p, !no_intent)?);
            }
            item.dnd = dnd;
            item.image_blur = blur;
            item.monk_apps = monk_apps;
            if !only_on.is_empty() {
                item.places = places_from(
                    &mut c,
                    stillwater_core::place::PlaceMode::Only,
                    &only_on,
                    hold_offline,
                )?;
            } else if !except_on.is_empty() {
                item.places = places_from(
                    &mut c,
                    stillwater_core::place::PlaceMode::Except,
                    &except_on,
                    false,
                )?;
            }
            if let Some(b) = &breaks {
                item.breaks = Some(parse_breaks(b)?);
            }
            for a in &autostart {
                item.autostart.push(parse_autostart(a)?);
            }
            if !item.autostart.is_empty() {
                item.enabled = false;
            }
            if let Some(r) = rotate {
                let (a, b) = r
                    .split_once('/')
                    .ok_or_else(|| anyhow!("--rotate wants ALLOWED/BLOCKED minutes, e.g. 50/10"))?;
                item.allowance = Allowance::Rotate {
                    allowed_minutes: a.parse()?,
                    blocked_minutes: b.parse()?,
                };
            }
            item.allowance_during = parse_allow_during(&allow_during)?;
            if item.allowance_during.is_some() && item.allowance == Allowance::None {
                bail!("--allow-during needs an allowance (--daily or --rotate)");
            }
            item.reentry = reentry.as_deref().map(parse_reentry).transpose()?.flatten();
            if item.reentry.is_some() && item.allowance == Allowance::None {
                bail!("--reentry needs an allowance (--daily or --rotate)");
            }
            if let Some(note) = fold_prompt_cooldown(&mut item) {
                eprintln!("{note}");
            }
            item.reenable = reenable
                .as_deref()
                .map(parse_reenable)
                .transpose()?
                .flatten();
            if let Some(s) = schedule_with_dates(schedule.as_deref(), &off, &on)? {
                item.schedule = s;
            }
            if let Some(p) = &pomodoro {
                let c = parse_pomodoro(p)?;
                item.ends_at = Some(c.end());
                item.schedule = stillwater_core::Schedule::Cycle(c);
            }
            let timed = duration.is_some() || pomodoro.is_some();
            let lock_spec = if lock.is_empty() {
                vec![if timed { "until".into() } else { "none".into() }]
            } else {
                lock
            };
            item.lock = parse_lock(&lock_spec, item.ends_at)?;
            let Reply::Created { id } = c.call(&Request::CreateItem { item })? else {
                bail!("unexpected reply")
            };
            if !cli.json {
                let v = c.item(id.0)?;
                print_view(&v);
            }
        }
        Cmd::Add { id, targets } => {
            update(&mut c, id, |i| apply_targets(i, &targets, true, false))?;
        }
        Cmd::Import { id, file } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let domains = read_blocklist(&text);
            if domains.is_empty() {
                bail!("no domains found in {}", file.display());
            }
            let n = domains.len();
            update(&mut c, id, |i| {
                for d in domains {
                    i.web.block.insert(
                        stillwater_core::WebPattern::parse(&d).map_err(|e| anyhow!("{d}: {e}"))?,
                    );
                }
                Ok(())
            })?;
            println!("imported {n} domains");
        }
        Cmd::Remove { id, targets } => update(&mut c, id, |i| {
            // For a focus item the targets are its allowed sites.
            let allowlist = i.kind == ItemKind::Focus;
            apply_targets(i, &targets, false, allowlist)
        })?,
        Cmd::Allow { id, targets } => {
            update(&mut c, id, |i| apply_targets(i, &targets, true, true))?;
        }
        Cmd::Enable { id } => update(&mut c, id, |i| {
            i.enabled = true;
            Ok(())
        })?,
        Cmd::Disable { id } => update(&mut c, id, |i| {
            i.enabled = false;
            Ok(())
        })?,
        Cmd::Session(SessionCmd::Start {
            id,
            minutes,
            intent,
        }) => {
            let id = ItemId(id);
            let Reply::Prompt { wait_left_secs } = c.call(&Request::OpenPrompt { id })? else {
                bail!("unexpected reply")
            };
            if wait_left_secs > 0 {
                if !cli.json {
                    println!("Waiting {wait_left_secs} s…");
                }
                std::thread::sleep(std::time::Duration::from_secs(wait_left_secs + 1));
            }
            c.call(&Request::StartSession {
                id,
                minutes: parse_minutes(&minutes)?,
                intent,
            })?;
            if !cli.json {
                println!("Session open.");
            }
        }
        Cmd::Stats { days, top, clear } => {
            if clear {
                c.call(&Request::ClearStats)?;
                println!("Statistics deleted.");
                return Ok(());
            }
            let Reply::Stats { days: list } = c.call(&Request::Stats { days })? else {
                bail!("unexpected reply")
            };
            if cli.json {
                return Ok(());
            }
            let mut totals: std::collections::BTreeMap<&str, u64> =
                std::collections::BTreeMap::new();
            for d in &list {
                for (k, v) in &d.secs {
                    *totals.entry(k.as_str()).or_default() += v;
                }
            }
            let mut sorted: Vec<_> = totals.into_iter().collect();
            sorted.sort_by_key(|kv| std::cmp::Reverse(kv.1));
            let hm = |s: u64| format!("{}h{:02}m", s / 3600, s % 3600 / 60);
            println!("Last {days} days:");
            for (k, v) in sorted.iter().take(top) {
                let (kind, name) = k.split_once(':').unwrap_or(("", k));
                println!(
                    "  {:>7}  {name}{}",
                    hm(*v),
                    if kind == "app" { " (app)" } else { "" }
                );
            }
            if sorted.is_empty() {
                println!("  nothing recorded yet");
            }
            println!("Per day:");
            for d in &list {
                println!("  {}  {}", d.date, hm(d.secs.values().sum()));
            }
        }
        Cmd::StartRound { id } => {
            c.call(&Request::StartRound { id: ItemId(id) })?;
            println!("Round started.");
        }
        Cmd::Session(SessionCmd::End { id }) => {
            c.call(&Request::EndSession { id: ItemId(id) })?;
        }
        Cmd::Delete { id } => {
            c.call(&Request::DeleteItem { id: ItemId(id) })?;
        }
        Cmd::Break { id } => {
            let id = ItemId(id);
            let Reply::BreakCode { code, left_today } = c.call(&Request::RequestBreak { id })?
            else {
                bail!("unexpected reply")
            };
            let typed = if code.is_empty() {
                String::new()
            } else {
                println!(
                    "Type this code to take the break ({left_today} left today):\n\n    {code}\n"
                );
                prompt_line("Code: ")?
            };
            c.call(&Request::TakeBreak {
                id,
                code: typed.trim().replace(' ', ""),
            })?;
            println!("Break started.");
        }
        Cmd::Pause { id, duration } => {
            let minutes = (parse_duration(&duration)?.as_secs() / 60).max(1) as u32;
            c.call(&Request::Pause {
                id: ItemId(id),
                minutes,
            })?;
        }
        Cmd::Lock { id, spec } => {
            let ends = c.item(id)?.item.ends_at;
            let lock = parse_lock(&spec, ends)?;
            update(&mut c, id, |i| {
                i.lock = lock;
                Ok(())
            })?;
        }
        Cmd::Unlock { target } => unlock(&mut c, target_of(&target)?)?,
        Cmd::Relock { target } => {
            c.call(&Request::Relock {
                target: target_of(&target)?,
            })?;
        }
        Cmd::Friend(f) => match f {
            FriendCmd::Set => {
                let current = current_friend(&mut c)?;
                let a = prompt_secret("New friend password (at least 17 characters): ")?;
                let b = prompt_secret("Again: ")?;
                if a != b {
                    bail!("the passwords do not match");
                }
                c.call(&Request::SetFriendPassword {
                    password: a,
                    current,
                })?;
                println!("Friend password set. Only a hash is stored.");
            }
            FriendCmd::Generate { length } => {
                let current = current_friend(&mut c)?;
                let Reply::GeneratedPassword { password } =
                    c.call(&Request::GenerateFriendPassword { length, current })?
                else {
                    bail!("unexpected reply")
                };
                println!(
                    "New friend password ({length} characters). Send it to your friend now — it will NOT be shown again:\n\n{password}\n\n\
                     Then clear your terminal (Ctrl+L / `clear`) so it is not left on screen."
                );
            }
            FriendCmd::Status => {
                let Reply::FriendStatus {
                    set,
                    locked_out_until,
                } = c.call(&Request::FriendStatus)?
                else {
                    bail!("unexpected reply")
                };
                println!("friend password: {}", if set { "set" } else { "not set" });
                if let Some(t) = locked_out_until {
                    println!("locked out after wrong guesses until {}", fmt_time(t));
                }
            }
        },
        Cmd::EmergencyStop { friend } => {
            let proof = if friend {
                Some(Proof::Friend {
                    password: prompt_secret("Friend password: ")?,
                })
            } else {
                None
            };
            c.call(&Request::EmergencyStop { proof })?;
            println!("Every item is now disabled.");
        }
        Cmd::Settings(s) => {
            let Reply::Settings { mut settings } = c.call(&Request::GetSettings)? else {
                bail!("unexpected reply")
            };
            match s {
                SettingsCmd::Show => {
                    if !cli.json {
                        println!("{}", serde_json::to_string_pretty(&settings)?);
                    }
                }
                SettingsCmd::Set { key, value } => {
                    let mut v = serde_json::to_value(&settings)?;
                    let parsed: serde_json::Value =
                        serde_json::from_str(&value).unwrap_or_else(|_| {
                            if key == "packs" {
                                serde_json::Value::Array(
                                    value
                                        .split(',')
                                        .map(|p| serde_json::Value::String(p.trim().to_owned()))
                                        .filter(|p| p != "")
                                        .collect(),
                                )
                            } else {
                                serde_json::Value::String(value)
                            }
                        });
                    // A day name for the first day of the week.
                    let parsed = match (&*key, &parsed) {
                        ("week_starts_on", serde_json::Value::String(d)) => {
                            match parse_days(d)?.as_slice() {
                                [one] => serde_json::Value::from(*one),
                                _ => bail!("week_starts_on is one day, e.g. mon or sun (or 0–6)"),
                            }
                        }
                        _ => parsed,
                    };
                    let obj = v.as_object_mut().ok_or_else(|| anyhow!("bad settings"))?;
                    if !obj.contains_key(&key) && key != "protection_lock" {
                        bail!("unknown setting {key:?}; see `stillwaterctl settings show`");
                    }
                    obj.insert(key, parsed);
                    settings = serde_json::from_value(v)?;
                    c.call(&Request::UpdateSettings { settings })?;
                }
                SettingsCmd::Protect { spec } => {
                    settings.protection_lock = parse_lock(&spec, None)?;
                    c.call(&Request::UpdateSettings { settings })?;
                }
            }
        }
        Cmd::Nuclear(cmd) => match cmd {
            NuclearCmd::Start {
                duration,
                harden_boot,
                yes,
            } => {
                let mins = u32::try_from(parse_duration(&duration)?.as_mins()).unwrap_or(u32::MAX);
                if !yes {
                    eprintln!(
                        "Nuclear mode turns off sudo, su and desktop password prompts until it ends.\n\
                         It cannot be shortened; only the friend password ends it early.\n\
                         Recovery if something goes wrong: /usr/local/share/doc/stillwater/RECOVERY.md"
                    );
                    if prompt_line("Type 'yes' to continue: ")? != "yes" {
                        bail!("cancelled");
                    }
                }
                let Reply::Nuclear { until, trial } = c.call(&Request::Nuclear {
                    minutes: mins,
                    harden_boot,
                })?
                else {
                    bail!("unexpected reply")
                };
                if trial {
                    println!(
                        "Trial run: admin rights are off for 5 minutes, until {}. Check that `sudo true` is refused now and works afterwards.",
                        fmt_time(until)
                    );
                } else {
                    println!("Nuclear mode on until {}.", fmt_time(until));
                }
            }
            NuclearCmd::Status => {
                let Reply::Status(s) = c.call(&Request::Status)? else {
                    bail!("unexpected reply")
                };
                match s.nuclear_until {
                    Some(t) => println!("on until {}", fmt_time(t)),
                    None => println!(
                        "off{}",
                        if s.nuclear_trial_done {
                            ""
                        } else {
                            " (the first start is a 5-minute trial)"
                        }
                    ),
                }
            }
            NuclearCmd::Release => {
                let password = prompt_secret("Friend password: ")?;
                c.call(&Request::NuclearRelease { password })?;
                println!("Nuclear mode ended; admin rights are back.");
            }
        },
        Cmd::Device(cmd) => match cmd {
            DeviceCmd::Start {
                action,
                duration,
                yes,
            } => {
                let action = match action.as_str() {
                    "lock" => stillwater_proto::DeviceAction::LockScreen,
                    "logout" => stillwater_proto::DeviceAction::LogOut,
                    _ => stillwater_proto::DeviceAction::Shutdown,
                };
                let minutes =
                    u32::try_from(parse_duration(&duration)?.as_mins()).unwrap_or(u32::MAX);
                if !yes {
                    let what = match action {
                        stillwater_proto::DeviceAction::LockScreen => "keep the screen locked",
                        stillwater_proto::DeviceAction::LogOut => {
                            "keep you logged out (save your work first)"
                        }
                        stillwater_proto::DeviceAction::Shutdown => {
                            "shut the computer down in a minute and keep it off"
                        }
                    };
                    eprint!(
                        "This will {what} for {duration} (the first time: 5 minutes). Only the friend password ends it early. Type yes to go on: "
                    );
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line)?;
                    if line.trim() != "yes" {
                        bail!("cancelled");
                    }
                }
                let Reply::Device { until, trial } =
                    c.call(&Request::Device { action, minutes })?
                else {
                    bail!("unexpected reply")
                };
                println!(
                    "Device block until {}{}",
                    fmt_time(until),
                    if trial {
                        " (first time: a 5-minute trial)"
                    } else {
                        ""
                    }
                );
            }
            DeviceCmd::Status => {
                let Reply::Status(s) = c.call(&Request::Status)? else {
                    bail!("unexpected reply")
                };
                match s.device {
                    Some(d) => println!("{:?} until {}", d.action, fmt_time(d.until)),
                    None => println!(
                        "No device block{}",
                        if s.device_trial_done {
                            ""
                        } else {
                            " (the first start is a 5-minute trial)"
                        }
                    ),
                }
            }
            DeviceCmd::Release => {
                let password = prompt_secret("Friend password: ")?;
                c.call(&Request::DeviceRelease { password })?;
                println!("Device block ended.");
            }
        },
        Cmd::ImageFilter {
            on,
            off,
            when,
            backend,
            model,
            threshold,
            on_battery,
            daily_limit,
            set_key,
            clear_key,
        } => {
            if set_key || clear_key {
                let key = if set_key {
                    Some(prompt_secret("API key: ")?)
                } else {
                    None
                };
                c.call(&Request::SetVisionApiKey { key })?;
                println!("API key {}", if set_key { "stored" } else { "removed" });
            }
            let Reply::Settings { mut settings } = c.call(&Request::GetSettings)? else {
                bail!("unexpected reply")
            };
            let f = &mut settings.image_filter;
            let before = f.clone();
            if let Some(w) = &when {
                f.only_with_blocks = w == "blocks";
            }
            if on {
                f.enabled = true;
            }
            if off {
                f.enabled = false;
            }
            if let Some(b) = backend {
                f.backend = serde_json::from_value(serde_json::Value::String(b.replace('-', "_")))
                    .map_err(|_| anyhow!("backends: local, openai-moderation, anthropic, openai, gemini, openrouter"))?;
            }
            if let Some(m) = model {
                f.model = m;
            }
            if let Some(t) = threshold {
                if !(1..=100).contains(&t) {
                    bail!("threshold is 1-100");
                }
                f.threshold = t;
            }
            if let Some(b) = on_battery {
                f.pause_on_battery = !b;
            }
            if let Some(d) = daily_limit {
                f.daily_cloud_limit = d;
            }
            if *f != before {
                c.call(&Request::UpdateSettings {
                    settings: settings.clone(),
                })?;
            }
            println!("{}", serde_json::to_string_pretty(&settings.image_filter)?);
        }
        Cmd::Lists(cmd) => match cmd {
            ListsCmd::Show => {
                let Reply::Lists { lists } = c.call(&Request::Lists)? else {
                    bail!("unexpected reply")
                };
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&lists)?);
                }
                for l in lists {
                    if cli.json {
                        break;
                    }
                    let state = if l.downloading {
                        "downloading…".to_owned()
                    } else if let Some(t) = l.updated_at {
                        format!(
                            "{} entries, updated {}",
                            l.entries,
                            t.strftime("%Y-%m-%d %H:%M UTC")
                        )
                    } else {
                        "not downloaded yet".to_owned()
                    };
                    println!("preset:{} — {state}", l.preset);
                    println!("    {}", l.url);
                    if let Some(e) = l.error {
                        println!("    last attempt failed: {e}");
                    }
                }
            }
            ListsCmd::Add { name, url } => {
                let mut s = get_settings(&mut c)?;
                let l = stillwater_core::item::CustomList { name, url };
                let preset = l.preset();
                s.custom_lists.retain(|o| o.name != l.name);
                s.custom_lists.insert(l);
                c.call(&Request::UpdateSettings { settings: s })?;
                if !cli.json {
                    println!(
                        "Added. Downloading now; use it as preset:{preset} (see `stillwaterctl lists show`)."
                    );
                }
            }
            ListsCmd::Remove { name } => {
                let mut s = get_settings(&mut c)?;
                let before = s.custom_lists.len();
                s.custom_lists.retain(|o| o.name != name);
                if s.custom_lists.len() == before {
                    bail!("no list called {name:?}");
                }
                c.call(&Request::UpdateSettings { settings: s })?;
            }
            ListsCmd::Refresh => {
                c.call(&Request::RefreshLists)?;
                if !cli.json {
                    println!("Downloading every list again.");
                }
            }
        },
        Cmd::Networks(cmd) => match cmd {
            NetworksCmd::List { rescan } => {
                if rescan {
                    // Results come in a few seconds after the scan starts.
                    networks(&mut c, true)?;
                    std::thread::sleep(Duration::from_secs(4));
                }
                let v = networks(&mut c, false)?;
                if !cli.json {
                    print_networks(&v);
                }
            }
            NetworksCmd::Save { key, label } => {
                let key = match key {
                    Some(k) => k,
                    None => current_key(&networks(&mut c, false)?)?,
                };
                let Reply::NetworkSaved { network } = c.call(&Request::SaveNetwork {
                    key,
                    label,
                    add_to: None,
                })?
                else {
                    bail!("unexpected reply")
                };
                if !cli.json {
                    println!(
                        "Saved {} (id {}). No password was read or stored.",
                        network.label, network.id
                    );
                }
            }
            NetworksCmd::AddAccessPoints { network, key } => {
                let v = networks(&mut c, false)?;
                let id = resolve_network(&v.saved, &network)?;
                let key = match key {
                    Some(k) => k,
                    None => current_key(&v)?,
                };
                let Reply::NetworkSaved { network } = c.call(&Request::SaveNetwork {
                    key,
                    label: String::new(),
                    add_to: Some(id),
                })?
                else {
                    bail!("unexpected reply")
                };
                if !cli.json {
                    println!(
                        "{} now has {} access points.",
                        network.label,
                        network.bssids.len()
                    );
                }
            }
            NetworksCmd::Rename { network, label } => {
                let id = resolve_network(&networks(&mut c, false)?.saved, &network)?;
                c.call(&Request::RenameNetwork { id, label })?;
            }
            NetworksCmd::Forget { network } => {
                let id = resolve_network(&networks(&mut c, false)?.saved, &network)?;
                c.call(&Request::ForgetNetwork { id })?;
                if !cli.json {
                    println!(
                        "Forgotten. Rules left without networks are in force everywhere until you pick new ones."
                    );
                }
            }
        },
        Cmd::Where {
            id,
            mode,
            networks: names,
            hold_offline,
        } => {
            let mode = match mode.as_str() {
                "only" => stillwater_core::place::PlaceMode::Only,
                "except" => stillwater_core::place::PlaceMode::Except,
                _ => stillwater_core::place::PlaceMode::Anywhere,
            };
            let places = places_from(&mut c, mode, &names, hold_offline)?;
            update(&mut c, id, |i| {
                i.places = places;
                Ok(())
            })?;
            if !cli.json {
                print_view(&c.item(id)?);
            }
        }
        Cmd::Reentry { id, spec } => {
            let r = parse_reentry(&spec)?;
            update(&mut c, id, |i| {
                i.reentry = r;
                Ok(())
            })?;
            if !cli.json {
                print_view(&c.item(id)?);
            }
        }
        Cmd::Reenable { id, spec } => {
            let r = parse_reenable(&spec)?;
            update(&mut c, id, |i| {
                i.reenable = r;
                Ok(())
            })?;
            if !cli.json {
                print_view(&c.item(id)?);
            }
        }
        Cmd::AllowDuring { id, times } => {
            let during = parse_allow_during(&times)?;
            update(&mut c, id, |i| {
                i.allowance_during = during;
                Ok(())
            })?;
            if !cli.json {
                print_view(&c.item(id)?);
            }
        }
        Cmd::Day { id, date, times } => {
            let date = parse_date(&date)?;
            let times = parse_day_times(&times)?;
            update(&mut c, id, |i| {
                if i.schedule == Schedule::Always {
                    i.schedule = Schedule::Weekly(WeekSchedule::on_days(
                        &[0, 1, 2, 3, 4, 5, 6],
                        &[TimeRange::WHOLE_DAY],
                    ));
                }
                let Schedule::Weekly(w) = &mut i.schedule else {
                    bail!("this rule has no weekly schedule");
                };
                match times {
                    Some(r) => {
                        w.dates.insert(date, r);
                    }
                    None => {
                        w.dates.remove(&date);
                    }
                }
                Ok(())
            })?;
            if !cli.json {
                print_view(&c.item(id)?);
            }
        }
        Cmd::Export {
            file,
            with_networks,
        } => {
            let password = if with_networks {
                let a = prompt_secret(
                    "Backup password for the saved networks (at least 8 characters): ",
                )?;
                if prompt_secret("Again: ")? != a {
                    bail!("the passwords differ");
                }
                Some(a)
            } else {
                None
            };
            let Reply::Backup { backup } = c.call(&Request::Export { password })? else {
                bail!("unexpected reply")
            };
            let text = serde_json::to_string_pretty(&backup)? + "\n";
            match file {
                Some(f) => {
                    std::fs::write(&f, text).with_context(|| format!("writing {}", f.display()))?;
                    if !cli.json {
                        println!(
                            "Saved {} rules and the settings to {}.",
                            backup.items.len(),
                            f.display()
                        );
                    }
                }
                None => print!("{text}"),
            }
        }
        Cmd::ImportBackup {
            file,
            replace,
            skip_networks,
        } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let backup: stillwater_proto::Backup =
                serde_json::from_str(&text).context("not a Stillwater backup file")?;
            let password = if backup.networks.is_some() && !skip_networks {
                Some(prompt_secret(
                    "This backup holds saved networks. Backup password: ",
                )?)
            } else {
                None
            };
            let Reply::Imported {
                created,
                skipped,
                settings_applied,
            } = c.call(&Request::Import {
                backup,
                replace,
                password,
                skip_networks,
            })?
            else {
                bail!("unexpected reply")
            };
            if !cli.json {
                println!(
                    "Added {} rules; settings {}.",
                    created.len(),
                    if settings_applied {
                        "restored"
                    } else {
                        "not changed"
                    }
                );
                for s in skipped {
                    println!("  skipped: {s}");
                }
            }
        }
        Cmd::CanUninstall => {
            let Reply::CanUninstall { allowed, reason } = c.call(&Request::CanUninstall)? else {
                bail!("unexpected reply")
            };
            if !allowed {
                eprintln!(
                    "Uninstalling is not allowed now: {}",
                    reason.unwrap_or_default()
                );
                std::process::exit(2);
            }
            println!("Uninstalling is allowed.");
        }
    }
    Ok(())
}

fn current_friend(c: &mut Client) -> Result<Option<String>> {
    let Reply::FriendStatus { set, .. } = c.call(&Request::FriendStatus)? else {
        bail!("unexpected reply")
    };
    if set {
        let cur = prompt_secret(
            "Current friend password (leave empty if no lock, device block or nuclear mode uses it): ",
        )?;
        Ok((!cur.is_empty()).then_some(cur))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocklists() {
        let t = "# comment\n0.0.0.0 ads.example.com\n127.0.0.1 localhost\nreddit.com\n*.tiktok.com.\n::1 ip6-localhost\n0.0.0.0 0.0.0.0\n";
        assert_eq!(
            read_blocklist(t),
            vec!["ads.example.com", "reddit.com", "tiktok.com"]
        );
    }

    #[test]
    fn prompt_cooldown_becomes_the_reentry_wait() -> Result<()> {
        use stillwater_core::item::{Reentry, ReentryReset};
        let mut i = BlockItem::new(ItemId(0), "yt");
        i.allowance = Allowance::Unlimited;
        i.prompt = Some(parse_prompt("30s/15m/3/1h", true)?);
        let note = fold_prompt_cooldown(&mut i).unwrap_or_default();
        assert!(note.contains("re-entry wait"), "{note}");
        assert_eq!(i.prompt.as_ref().map(|p| p.cooldown_secs), Some(0));
        assert_eq!(
            i.reentry,
            Some(Reentry {
                wait_secs: 3600,
                add_secs: 0,
                reset: ReentryReset::Day
            })
        );
        // With --reentry too: the longer wait, keeping its other parts.
        i.prompt = Some(parse_prompt("30s/15m/3/10m", true)?);
        i.reentry = parse_reentry("30m+15m/slots")?;
        assert!(fold_prompt_cooldown(&mut i).is_some());
        assert_eq!(
            i.reentry.map(|r| (r.wait_secs, r.add_secs)),
            Some((1800, 900))
        );
        // No 4th field: nothing to say.
        i.prompt = Some(parse_prompt("30s/15m", true)?);
        assert!(fold_prompt_cooldown(&mut i).is_none());
        Ok(())
    }

    #[test]
    fn reentry_and_reenable_specs() -> Result<()> {
        use stillwater_core::item::{Reenable, Reentry, ReentryReset};
        assert_eq!(
            parse_reentry("30m+15m/day")?,
            Some(Reentry {
                wait_secs: 1800,
                add_secs: 900,
                reset: ReentryReset::Day
            })
        );
        assert_eq!(
            parse_reentry("2h/slots")?,
            Some(Reentry {
                wait_secs: 7200,
                add_secs: 0,
                reset: ReentryReset::Slots
            })
        );
        assert_eq!(
            parse_reentry("45s")?.map(|r| (r.wait_secs, r.reset)),
            Some((45, ReentryReset::Day))
        );
        assert_eq!(parse_reentry("off")?, None);
        assert!(parse_reentry("30m/week").is_err());
        assert_eq!(
            parse_reenable("daily@00:00")?,
            Some(Reenable {
                days: (0..7).collect(),
                times: vec![0]
            })
        );
        assert_eq!(
            parse_reenable("wed,mon@13:00,00:00")?,
            Some(Reenable {
                days: vec![0, 2],
                times: vec![0, 780]
            })
        );
        assert!(parse_reenable("daily").is_err());
        assert!(parse_reenable("daily@24:00").is_err());
        assert_eq!(parse_reenable("off")?, None);
        Ok(())
    }

    #[test]
    fn lock_specs() -> Result<()> {
        let v = |s: &[&str]| s.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let l = parse_lock(&v(&["friend", "cooldown:30m+hold", "code:64"]), None)?;
        let Some(l) = l else { bail!("no lock") };
        assert_eq!(
            l.kinds,
            vec![
                LockKind::Friend,
                LockKind::Cooldown {
                    wait_secs: 1800,
                    relock_secs: 3600
                },
                LockKind::Code { length: 64 }
            ]
        );
        assert!(l.hold_while_active);
        assert!(lock_text(Some(&l)).starts_with("all of: friend password + cooldown"));
        assert_eq!(parse_lock(&v(&["none"]), None)?, None);
        assert!(parse_lock(&v(&["none", "friend"]), None).is_err());
        assert!(parse_lock(&v(&["friend", "friend"]), None).is_err());
        let one = parse_lock(&v(&["restart"]), None)?;
        assert_eq!(one.map(|l| l.kinds), Some(vec![LockKind::Restart]));
        // Comma-separated on the command line.
        let cli = Cli::try_parse_from([
            "stillwaterctl",
            "block",
            "x.com",
            "--lock",
            "friend,code:16",
            "--lock",
            "restart",
        ])?;
        let Cmd::Block { lock, .. } = cli.cmd else {
            bail!("not block")
        };
        assert_eq!(lock, v(&["friend", "code:16", "restart"]));
        Ok(())
    }

    #[test]
    fn allowance_flags() -> Result<()> {
        use stillwater_core::allowance::Period;
        assert_eq!(parse_allowance("unlimited", None)?, Allowance::Unlimited);
        assert_eq!(parse_allowance("Unlimited", None)?, Allowance::Unlimited);
        assert!(parse_allowance("unlimited", Some("week")).is_err());
        assert_eq!(
            parse_allowance("2h", Some("week"))?,
            Allowance::Daily {
                minutes: 120,
                period: Period::Week
            }
        );
        assert_eq!(
            parse_allowance("30", Some("3h"))?,
            Allowance::Rolling {
                minutes: 30,
                hours: 3
            }
        );
        assert!(parse_allowance("30", Some("fortnight")).is_err());
        // The CLI parses "30 hours a day"; the daemon's validation refuses it.
        let mut item = BlockItem::new(ItemId(0), "x");
        item.allowance = parse_allowance("30h", None)?;
        assert!(item.validate().is_err());
        Ok(())
    }

    #[test]
    fn schedule_dates() -> Result<()> {
        use jiff::civil::date;
        let r = |s: &str| s.parse::<TimeRange>().unwrap_or(TimeRange::WHOLE_DAY);
        let Some(Schedule::Weekly(w)) = schedule_with_dates(
            Some("mon-fri 09:00-17:00"),
            &["2026-12-25".into()],
            &[
                "2026-12-31@09:00-12:00,22:00-02:00".into(),
                "2027-01-02".into(),
            ],
        )?
        else {
            bail!("not weekly")
        };
        assert_eq!(w.mon, vec![r("09:00-17:00")]);
        assert_eq!(w.dates.get(&date(2026, 12, 25)), Some(&Vec::new()));
        assert_eq!(
            w.dates.get(&date(2026, 12, 31)),
            Some(&vec![r("09:00-12:00"), r("22:00-02:00")])
        );
        assert_eq!(
            w.dates.get(&date(2027, 1, 2)),
            Some(&vec![TimeRange::WHOLE_DAY])
        );
        // Only --on: a one-off; only --off: all week but those days.
        let Some(Schedule::Weekly(once)) =
            schedule_with_dates(None, &[], &["2027-01-02@20:00-21:00".into()])?
        else {
            bail!("not weekly")
        };
        assert!((0..7).all(|d| once.day(d).is_empty()));
        let Some(Schedule::Weekly(holiday)) =
            schedule_with_dates(None, &["2026-12-25".into()], &[])?
        else {
            bail!("not weekly")
        };
        assert_eq!(holiday.sun, vec![TimeRange::WHOLE_DAY]);
        assert!(schedule_with_dates(None, &["2026-02-30".into()], &[]).is_err());
        assert!(schedule_with_dates(None, &["2026-12-25".into()], &["2026-12-25".into()]).is_err());
        assert_eq!(schedule_with_dates(None, &[], &[])?, None);
        assert_eq!(parse_day_times("off")?, Some(Vec::new()));
        assert_eq!(parse_day_times("routine")?, None);
        assert!(parse_day_times("9-5").is_err());
        let lines = schedule_lines(&Schedule::Weekly(w));
        assert_eq!(lines[0], "schedule: Mon Tue Wed Thu Fri 09:00-17:00");
        assert_eq!(
            lines[1],
            "dates: Fri 2026-12-25 off; Thu 2026-12-31 09:00-12:00, 22:00-02:00; Sat 2027-01-02 00:00-24:00"
        );
        Ok(())
    }

    #[test]
    fn allow_during_spec() -> Result<()> {
        let r = |s: &str| s.parse::<TimeRange>().unwrap_or(TimeRange::WHOLE_DAY);
        assert_eq!(parse_allow_during(&[])?, None);
        assert_eq!(parse_allow_during(&["all".into()])?, None);
        let Some(w) = parse_allow_during(&[
            "mon-fri 13:00-17:00".into(),
            "sat 10:00-12:00".into(),
            "mon 13:00-17:00".into(),
        ])?
        else {
            bail!("expected times")
        };
        assert_eq!(w.mon, vec![r("13:00-17:00")]);
        assert_eq!(w.fri, vec![r("13:00-17:00")]);
        assert_eq!(w.sat, vec![r("10:00-12:00")]);
        assert!(w.sun.is_empty() && w.dates.is_empty());
        assert_eq!(
            week_lines("allowance only", &w),
            vec!["allowance only: Mon Tue Wed Thu Fri 13:00-17:00; Sat 10:00-12:00"]
        );
        assert!(parse_allow_during(&["mon-fri 1pm-5pm".into()]).is_err());
        Ok(())
    }

    #[test]
    fn pomodoro_spec() -> Result<()> {
        let c = parse_pomodoro("25/5x4")?;
        assert_eq!((c.work_minutes, c.break_minutes, c.rounds), (25, 5, 4));
        assert_eq!(parse_pomodoro("50/10")?.rounds, 4);
        assert!(parse_pomodoro("0/5").is_err());
        Ok(())
    }
}
