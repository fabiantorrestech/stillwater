//! stillwaterd — Stillwater's root daemon.

mod browsers;
mod daemon;
mod device;
mod guard;
mod lists;
mod netstore;
mod nuclear;
mod protect;
mod secrets;
mod server;
mod session;
mod stats;
mod store;
mod sysconfig;
mod watchlink;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use stillwater_sys::clock::SystemClock;
use stillwater_sys::fsutil::ensure_dir;
use stillwater_sys::hosts::HostsFile;
use stillwater_sys::procs::LinuxProcs;
use stillwater_sys::sysconf::SystemRunner;
use tokio::sync::Mutex;
use tracing::info;

use crate::daemon::{Backends, Daemon, WatchState};
use crate::store::Store;

#[derive(Debug, Parser)]
#[command(version, about = "Stillwater's root daemon")]
struct Args {
    /// Account that may control Stillwater (besides root).
    #[arg(long)]
    owner_uid: u32,
    #[arg(long, default_value = "/var/lib/stillwater")]
    state_dir: PathBuf,
    #[arg(long, default_value = "/run/stillwater")]
    run_dir: PathBuf,
    #[arg(long, default_value = "/usr/local/share/stillwater")]
    data_dir: PathBuf,
    /// Downloaded website lists (readable by the watcher).
    #[arg(long, default_value = "/var/lib/stillwater-lists")]
    lists_dir: PathBuf,
    /// Never download website lists.
    #[arg(long)]
    no_downloads: bool,
    #[arg(long, default_value = "/etc/hosts")]
    hosts: PathBuf,
    /// System user the watcher runs as.
    #[arg(long, default_value = "stillwater")]
    watcher_user: String,
    /// Log to stderr instead of the journal.
    #[arg(long)]
    stderr: bool,
    /// Do not manage browser policies, the firewall table or DNS
    /// (unprivileged test runs).
    #[arg(long)]
    no_system_config: bool,
    /// A practice copy for testing: implies --no-system-config and
    /// --no-downloads, never signals a process (apps are left alone) and
    /// logs notifications instead of showing them. Use with private
    /// --state-dir/--run-dir/--hosts paths (scripts/sandbox.sh does).
    #[arg(long)]
    sandbox: bool,
    /// Remove browser policies, the firewall table and the DNS drop-in,
    /// then exit (used by uninstall.sh).
    #[arg(long)]
    remove_system_config: bool,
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
            .with(j.with_syslog_identifier("stillwaterd".into()))
            .init(),
        None => reg
            .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
            .init(),
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    init_logging(args.stderr);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(run(args))
}

/// The OS access the daemon uses; a sandbox never signals a process.
fn backends(args: &Args) -> Backends {
    Backends {
        hosts: Box::new(HostsFile {
            path: args.hosts.clone(),
        }),
        procs: if args.sandbox {
            Box::new(stillwater_sys::procs::FakeProcs::default())
        } else {
            Box::new(LinuxProcs::default())
        },
        clock: Box::new(SystemClock),
        notifier: if args.sandbox {
            Box::new(stillwater_sys::notify::LogNotifier::default())
        } else {
            Box::new(stillwater_sys::notify::SessionNotifier::new(args.owner_uid))
        },
        sysconf: (!args.no_system_config)
            .then(|| crate::sysconfig::SystemConfig::new("/".into(), Box::new(SystemRunner))),
        // Only reads which network is up (a sandbox may too).
        net: Box::new(stillwater_sys::netid::NmProbe::default()),
    }
}

async fn run(args: Args) -> Result<()> {
    if args.remove_system_config {
        let mut sc = crate::sysconfig::SystemConfig::new("/".into(), Box::new(SystemRunner));
        sc.remove_all();
        info!("system configuration removed");
        return Ok(());
    }
    let mut args = args;
    if args.sandbox {
        args.no_system_config = true;
        args.no_downloads = true;
    }
    ensure_dir(&args.state_dir, 0o700).context("state dir")?;
    ensure_dir(&args.state_dir.join("secrets"), 0o700).context("secrets dir")?;
    ensure_dir(&args.run_dir, 0o755).context("run dir")?;

    let store = Store {
        dir: args.state_dir.clone(),
    };
    let preset_dirs = vec![args.data_dir.join("presets"), args.lists_dir.clone()];
    if !args.no_downloads {
        ensure_dir(&args.lists_dir, 0o755).context("lists dir")?;
    }
    let presets = stillwater_sys::presets::load(&preset_dirs);
    for (name, p) in &presets {
        info!(name, entries = p.len(), "preset loaded");
    }
    let backends = backends(&args);
    let mut daemon = Daemon::new(store, presets, args.owner_uid, backends)
        .context("loading state (refusing to start rather than lift blocks)")?;
    if !args.no_downloads {
        daemon.set_lists(
            crate::lists::Lists::new(Some(args.lists_dir.clone()), crate::lists::curl_fetcher()),
            preset_dirs,
        );
    }

    // The watcher runs as the `stillwater` system user.
    let watcher_uid = nix::unistd::User::from_name(&args.watcher_user)
        .ok()
        .flatten()
        .map(|u| u.uid.as_raw());
    let (watch_tx, watch_rx) = tokio::sync::watch::channel(Vec::new());
    let mut watch = WatchState::new(watcher_uid, args.run_dir.clone(), watch_tx);
    watch.extension_version = std::fs::read(args.data_dir.join("extension-unpacked/manifest.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["version"].as_str().map(str::to_owned));
    daemon.set_watch(watch);
    let daemon = Arc::new(Mutex::new(daemon));
    if let Some(uid) = watcher_uid {
        let l =
            watchlink::bind(&args.run_dir.join("watch.sock")).context("binding watcher socket")?;
        tokio::spawn(watchlink::serve(l, uid, daemon.clone(), watch_rx));
    } else {
        tracing::warn!(user = %args.watcher_user, "watcher user not found; window rules, allowances and the extension link are off");
    }

    let listener =
        server::bind(&args.run_dir.join("ctl.sock")).context("binding control socket")?;
    info!(
        version = env!("CARGO_PKG_VERSION"),
        owner = args.owner_uid,
        "stillwaterd started"
    );
    tokio::spawn(server::serve(listener, daemon.clone()));

    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut n: u64 = 0;
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let mut d = daemon.lock().await;
                if n % 60 == 0 {
                    d.refresh_timezone();
                }
                d.tick();
                n = n.wrapping_add(1);
            }
            _ = sigterm.recv() => {
                info!("stopping");
                let mut d = daemon.lock().await;
                let now = jiff::Timestamp::now();
                d.resume_held();
                d.save_runtime(now);
                break;
            }
        }
    }
    Ok(())
}
