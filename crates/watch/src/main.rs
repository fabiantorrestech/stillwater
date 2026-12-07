//! stillwater-watch — runs as the `stillwater` system user. It watches X11
//! windows and idle time, serves the browser extensions, counts allowance
//! use and reports to stillwaterd. It has no authority of its own: it can
//! only ask the daemon to act.

mod link;
mod policy;
mod vision;
mod ws;
mod x11;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::Parser;
use stillwater_core::apps::{AppPattern, ProcInfo};
use stillwater_core::engine::{self, PageVerdict, PresetLibrary};
use stillwater_core::item::{AppAction, ItemId};
use stillwater_proto::ext::WS_PORT;
use stillwater_proto::watch::{ExtensionReport, FromWatch, ToWatch, WATCH_SOCKET};
use tokio::sync::{mpsc, watch};
use tracing::info;

use crate::policy::Policy;
use crate::ws::{Hub, SharedHub, SharedPolicy};
use crate::x11::{XCmd, XState};

#[derive(Debug, Parser)]
#[command(version, about = "Stillwater's window and browser watcher")]
struct Args {
    #[arg(long, default_value = WATCH_SOCKET)]
    socket: PathBuf,
    #[arg(long, default_value_t = WS_PORT)]
    port: u16,
    #[arg(long, default_value = "/usr/local/share/stillwater")]
    data_dir: PathBuf,
    /// Website lists the daemon downloads.
    #[arg(long, default_value = "/var/lib/stillwater-lists")]
    lists_dir: PathBuf,
    #[arg(long, default_value = stillwater_proto::vision::VISION_SOCKET)]
    vision_socket: PathBuf,
    #[arg(long)]
    stderr: bool,
}

/// No input for this long counts as away.
const IDLE_MS: u64 = 60_000;
/// Browser reports older than this are stale.
const FRESH: Duration = Duration::from_secs(12);

/// Window classes of browsers, matched case-insensitively.
fn browser_of_class(class: &str) -> Option<&'static str> {
    let c = class.to_ascii_lowercase();
    [
        ("firefox", "firefox"),
        ("navigator", "firefox"),
        ("brave", "brave"),
        ("chromium", "chromium"),
        ("google-chrome", "chrome"),
    ]
    .into_iter()
    .find(|(k, _)| c.contains(k))
    .map(|(_, b)| b)
}

/// What the watcher can learn about another user's process without root.
fn proc_info(pid: i32) -> Option<ProcInfo> {
    let dir = Path::new("/proc").join(pid.to_string());
    let comm = std::fs::read_to_string(dir.join("comm"))
        .ok()?
        .trim()
        .to_owned();
    let cgroup = std::fs::read_to_string(dir.join("cgroup")).unwrap_or_default();
    let flatpak_id = cgroup.lines().find_map(|l| {
        let scope = l.rsplit('/').next()?;
        let rest = scope.strip_prefix("app-flatpak-")?.strip_suffix(".scope")?;
        rest.rsplit_once('-').map(|(id, _)| id.to_owned())
    });
    // argv[0] is readable for other users' processes (exe is not).
    let argv0 = std::fs::read(dir.join("cmdline")).ok().and_then(|b| {
        let first = b.split(|c| *c == 0).next()?;
        (!first.is_empty()).then(|| String::from_utf8_lossy(first).into_owned())
    });
    Some(ProcInfo {
        pid,
        uid: 0,
        comm,
        exe: None,
        argv0,
        flatpak_id,
    })
}

/// Programs left running in a terminal (their rule doesn't close
/// terminal programs): the terminal window they run in, or their own
/// window, is kept out of reach while they are blocked.
fn keeps_terminal_program_out(p: &Policy, w: &stillwater_core::apps::WindowInfo) -> bool {
    let Some(pid) = w.pid else { return false };
    let own = has_tty(pid)
        && proc_info(pid)
            .is_some_and(|pi| engine::terminal_verdict(&p.state, &p.eval, &pi).is_some());
    own || (is_terminal(&w.class)
        && terminal_programs(pid)
            .iter()
            .any(|prog| engine::terminal_verdict(&p.state, &p.eval, prog).is_some()))
}

/// Items counted for the programs running in a terminal window in front.
fn terminal_counts(p: &Policy, w: &stillwater_core::apps::WindowInfo) -> Vec<ItemId> {
    let Some(pid) = w.pid.filter(|_| is_terminal(&w.class)) else {
        return vec![];
    };
    terminal_programs(pid)
        .iter()
        .flat_map(|prog| engine::counting_items_for_app(&p.state, &p.eval, Some(prog), w))
        .collect()
}

/// Whether a process has a controlling terminal.
fn has_tty(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| {
            let rest = s.rsplit_once(") ")?.1.to_owned();
            rest.split_whitespace().nth(4)?.parse::<i64>().ok()
        })
        .is_some_and(|t| t != 0)
}

/// Whether a window class is a terminal emulator.
fn is_terminal(class: &str) -> bool {
    let c = class.to_lowercase();
    c.contains("term")
        || [
            "konsole",
            "kitty",
            "alacritty",
            "tilix",
            "urxvt",
            "foot",
            "guake",
            "tilda",
            "ptyxis",
            "kgx",
            "console",
            "ghostty",
            "wezterm",
            "terminator",
            "terminology",
            "yakuake",
        ]
        .iter()
        .any(|t| c.contains(t))
}

/// Programs running in the foreground of a terminal window's tabs: the
/// descendants of its process that lead their terminal's foreground job.
fn terminal_programs(window_pid: i32) -> Vec<ProcInfo> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return vec![];
    };
    // pid -> (ppid, pgrp, tpgid)
    let mut table: std::collections::HashMap<i32, (i32, i32, i32)> =
        std::collections::HashMap::new();
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        // Fields after "(comm) ": state ppid pgrp session tty_nr tpgid
        let Some(rest) = stat.rsplit_once(") ").map(|(_, r)| r) else {
            continue;
        };
        let f: Vec<&str> = rest.split_whitespace().collect();
        let num = |i: usize| f.get(i).and_then(|v| v.parse::<i32>().ok());
        if let (Some(ppid), Some(pgrp), Some(tpgid)) = (num(1), num(2), num(5)) {
            table.insert(pid, (ppid, pgrp, tpgid));
        }
    }
    let descends = |mut pid: i32| {
        for _ in 0..64 {
            match table.get(&pid) {
                Some((ppid, _, _)) if *ppid == window_pid => return true,
                Some((ppid, _, _)) if *ppid > 1 => pid = *ppid,
                _ => return false,
            }
        }
        false
    };
    table
        .iter()
        .filter(|(pid, (_, pgrp, tpgid))| pgrp == tpgid && **pid != window_pid && descends(**pid))
        .filter_map(|(pid, _)| proc_info(*pid))
        .collect()
}

fn load_presets(data_dir: &Path, lists_dir: &Path) -> PresetLibrary {
    stillwater_sys::presets::load(&[data_dir.join("presets"), lists_dir.to_owned()])
}

fn load_packs(dir: &Path) -> std::collections::BTreeMap<String, serde_json::Value> {
    let mut out = std::collections::BTreeMap::new();
    for e in std::fs::read_dir(dir.join("packs"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let Ok(text) = std::fs::read_to_string(e.path()) else {
            continue;
        };
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) => {
                if let Some(id) = v.get("id").and_then(|i| i.as_str()) {
                    out.insert(id.to_owned(), v);
                }
            }
            Err(err) => tracing::warn!(file = %e.path().display(), error = %err, "bad pack file"),
        }
    }
    out
}

fn init_logging(stderr: bool) {
    use tracing_subscriber::prelude::*;
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let journald = if stderr {
        None
    } else {
        tracing_journald::layer().ok()
    };
    let reg = tracing_subscriber::registry().with(filter);
    match journald {
        Some(j) => reg
            .with(j.with_syslog_identifier("stillwater-watch".into()))
            .init(),
        None => reg
            .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
            .init(),
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    init_logging(args.stderr);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(args))
}

async fn run(args: Args) -> Result<()> {
    let policy: SharedPolicy = Arc::new(Mutex::new(Policy {
        presets: load_presets(&args.data_dir, &args.lists_dir),
        packs: load_packs(&args.data_dir),
        extension_version: std::fs::read(args.data_dir.join("extension-unpacked/manifest.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| v["version"].as_str().map(str::to_owned)),
        ..Policy::default()
    }));
    let hub: SharedHub = Arc::new(Mutex::new(Hub::default()));

    let (in_tx, mut in_rx) = mpsc::channel::<ToWatch>(16);
    let (out_tx, out_rx) = mpsc::channel::<FromWatch>(64);
    tokio::spawn(link::run(args.socket.clone(), in_tx, out_rx));

    // Images to stillwater-vision and its configuration.
    let (img_tx, img_rx) = mpsc::channel::<(u64, String)>(128);
    let (vcfg_tx, vcfg_rx) = watch::channel(stillwater_core::item::ImageFilter::default());
    if let Ok(mut h) = hub.lock() {
        h.vision_tx = Some(img_tx);
        h.daemon_tx = Some(out_tx.clone());
    }
    tokio::spawn(vision::run(
        args.vision_socket.clone(),
        hub.clone(),
        img_rx,
        vcfg_rx,
    ));

    let (x_tx, x_rx) = watch::channel(XState::default());
    let (xcmd_tx, xcmd_rx) = std::sync::mpsc::channel::<XCmd>();
    x11::spawn(x_tx, xcmd_rx);

    {
        let (hub, policy, out) = (hub.clone(), policy.clone(), out_tx.clone());
        tokio::spawn(async move {
            if let Err(e) = ws::serve(args.port, hub, policy, out).await {
                tracing::error!(error = %e, "extension server stopped");
            }
        });
    }

    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut usage: BTreeMap<ItemId, u64> = BTreeMap::new();
    let mut seen: BTreeMap<String, u64> = BTreeMap::new();
    let mut recently_closed: HashMap<i32, Instant> = HashMap::new();
    let mut n: u64 = 0;
    info!("stillwater-watch started");
    loop {
        tokio::select! {
            msg = in_rx.recv() => {
                let Some(msg) = msg else { break };
                match msg {
                    ToWatch::Snapshot(s) => {
                        vcfg_tx.send_if_modified(|c| {
                            let new = &s.state.settings.image_filter;
                            if c == new { false } else { *c = new.clone(); true }
                        });
                        if let Ok(mut p) = policy.lock() {
                            if p.have_snapshot && s.presets_rev != p.presets_rev {
                                p.presets = load_presets(&args.data_dir, &args.lists_dir);
                                info!("website lists reloaded");
                            }
                            p.presets_rev = s.presets_rev;
                            p.apply(s);
                        }
                        ws::push_policy(&hub, &policy);
                    }
                    ToWatch::Display { display, .. } => { let _ = xcmd_tx.send(XCmd::SetDisplay(Some(display))); }
                    ToWatch::NoDisplay => { let _ = xcmd_tx.send(XCmd::SetDisplay(None)); }
                    ToWatch::SessionResult { fid, ok, message } => {
                        if let Ok(mut h) = hub.lock() { h.session_result(fid, ok, message); }
                    }
                    ToWatch::PortOwner { port, pid, browser } => {
                        if let Ok(mut h) = hub.lock() { h.attest(port, pid, browser.as_deref()); }
                    }
                }
            }
            _ = tick.tick() => {
                let xs = x_rx.borrow().clone();
                let (counted, closes, minimizes) = second(&xs, &hub, &policy, &mut recently_closed);
                for id in counted { *usage.entry(id).or_default() += 1; }
                if let Some(k) = activity(&xs, &hub, &policy) { *seen.entry(k).or_default() += 1; }
                for c in closes { let _ = out_tx.try_send(c); }
                for w in minimizes { let _ = xcmd_tx.send(XCmd::Minimize(w)); }
                n = n.wrapping_add(1);
                if n % 5 == 0 {
                    if !usage.is_empty() {
                        let _ = out_tx.try_send(FromWatch::Usage { items: std::mem::take(&mut usage).into_iter().collect() });
                    }
                    let _ = out_tx.try_send(FromWatch::Extensions { list: extension_reports(&hub) });
                    recently_closed.retain(|_, t| t.elapsed() < Duration::from_secs(10));
                }
                if n % 60 == 0 && !seen.is_empty() {
                    let _ = out_tx.try_send(FromWatch::Activity { entries: std::mem::take(&mut seen).into_iter().collect() });
                }
            }
        }
    }
    Ok(())
}

/// One second of watching: which items' allowances the user is spending,
/// which windows' apps to close, which windows to minimise.
/// What you are looking at this second, for statistics: `site:HOST` or
/// `app:CLASS`. Nothing while away (unless a tab plays sound), and
/// private-window tabs only when the settings allow it.
fn activity(xs: &XState, hub: &SharedHub, policy: &SharedPolicy) -> Option<String> {
    let (keep, private_ok) = {
        let p = policy.lock().ok()?;
        let s = &p.state.settings;
        (s.stats_keep_days > 0 && p.have_snapshot, s.stats_private)
    };
    if !keep || !xs.connected {
        return None;
    }
    let active = xs.active.as_ref()?;
    let away = xs.idle_ms >= IDLE_MS;
    if let Some(browser) = browser_of_class(&active.info.class) {
        let h = hub.lock().ok()?;
        let tab = h
            .conns
            .values()
            .filter(|c| c.browser == browser)
            .filter_map(|c| c.active.as_ref())
            .filter(|t| t.focused && t.at.elapsed() < FRESH)
            .max_by_key(|t| t.at)?;
        if (away && !tab.audible) || (tab.private && !private_ok) {
            return None;
        }
        let page = stillwater_core::web::Page::parse(tab.url.as_deref()?, None)?;
        let host = page.host();
        let host = host.strip_prefix("www.").unwrap_or(&host);
        return (!host.is_empty()).then(|| format!("site:{host}"));
    }
    if away || active.info.class.is_empty() {
        return None;
    }
    Some(format!("app:{}", active.info.class.to_ascii_lowercase()))
}

fn second(
    xs: &XState,
    hub: &SharedHub,
    policy: &SharedPolicy,
    recently_closed: &mut HashMap<i32, Instant>,
) -> (Vec<ItemId>, Vec<FromWatch>, Vec<u32>) {
    let (mut counted, mut closes, mut minimizes) = (Vec::new(), Vec::new(), Vec::new());
    let Ok(p) = policy.lock() else {
        return (counted, closes, minimizes);
    };
    if !p.have_snapshot || !xs.connected {
        return (counted, closes, minimizes);
    }

    // Window rules (class / title), and "minimise" items by process.
    for w in &xs.windows {
        let proc_ = || w.info.pid.and_then(proc_info);
        let is_browser = browser_of_class(&w.info.class).is_some();
        if engine::monk_verdict(&p.state, &p.eval, &w.info, proc_().as_ref(), is_browser).is_some()
        {
            minimizes.push(w.id);
            continue;
        }
        if engine::minimize_verdict(&p.state, &p.eval, &w.info, proc_().as_ref()).is_some() {
            minimizes.push(w.id);
            continue;
        }
        if keeps_terminal_program_out(&p, &w.info) {
            minimizes.push(w.id);
            continue;
        }
        let Some(item) = engine::window_verdict(&p.state, &p.eval, &w.info) else {
            continue;
        };
        let action = p.state.item(item).map(|i| i.app_action).unwrap_or_default();
        let by_title = p.state.item(item).is_some_and(|i| {
            i.apps
                .iter()
                .any(|a| matches!(a, AppPattern::WindowTitle(_)) && a.matches_window(&w.info))
        });
        let minimize = match action {
            AppAction::Minimize => true,
            AppAction::Close => false,
            AppAction::Auto => by_title,
        };
        if minimize || browser_of_class(&w.info.class).is_some() {
            // Never kill a whole browser over one window title; hide it.
            minimizes.push(w.id);
        } else if let Some(pid) = w.info.pid
            && !recently_closed.contains_key(&pid)
        {
            recently_closed.insert(pid, Instant::now());
            closes.push(FromWatch::Close {
                pid,
                item,
                reason: format!("window class {}", w.info.class),
            });
        }
    }

    // Allowance use.
    let Some(active) = &xs.active else {
        return (counted, closes, minimizes);
    };
    let away = xs.idle_ms >= IDLE_MS;
    if let Some(browser) = browser_of_class(&active.info.class) {
        let Ok(h) = hub.lock() else {
            return (counted, closes, minimizes);
        };
        // Only connections the daemon attested as this browser count (a
        // fake client claiming to be one can't hide the real tab), and any
        // fresh focused tab on a counted page counts, not just the newest.
        // (If none is attested yet, e.g. just after start, use what there is.)
        let any_attested = h
            .conns
            .values()
            .any(|c| c.browser == browser && c.attested_browser.as_deref() == Some(browser));
        for t in h
            .conns
            .values()
            .filter(|c| {
                c.browser == browser
                    && (!any_attested || c.attested_browser.as_deref() == Some(browser))
            })
            .filter_map(|c| c.active.as_ref())
            .filter(|t| t.focused && t.at.elapsed() < FRESH)
        {
            if (!away || t.audible)
                && let Some(url) = &t.url
                && let PageVerdict::Count { items } = p.verdict(url, t.title.as_deref(), None)
            {
                counted.extend(items);
            }
        }
    } else if !away {
        let proc_ = active.info.pid.and_then(proc_info);
        counted.extend(engine::counting_items_for_app(
            &p.state,
            &p.eval,
            proc_.as_ref(),
            &active.info,
        ));
        // A terminal in front: the programs running in it count too (a
        // rule on exe:claude counts while Claude Code is in front).
        for id in terminal_counts(&p, &active.info) {
            if !counted.contains(&id) {
                counted.push(id);
            }
        }
    }
    (counted, closes, minimizes)
}

fn extension_reports(hub: &SharedHub) -> Vec<ExtensionReport> {
    let Ok(h) = hub.lock() else { return vec![] };
    h.conns
        .values()
        .map(|c| ExtensionReport {
            browser: c
                .attested_browser
                .clone()
                .unwrap_or_else(|| c.browser.clone()),
            pid: c.pid,
            version: c.version.clone(),
            incognito_allowed: c.incognito_allowed,
            install_type: c.install_type.clone(),
            seconds_since_seen: c.last_seen.elapsed().as_secs(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_classes() {
        for c in [
            "Gnome-terminal",
            "kitty",
            "Alacritty",
            "konsole",
            "XTerm",
            "org.wezfurlong.wezterm",
            "Xfce4-terminal",
        ] {
            assert!(is_terminal(c), "{c}");
        }
        for c in ["Brave-browser", "code", "Slack"] {
            assert!(!is_terminal(c), "{c}");
        }
    }
}
