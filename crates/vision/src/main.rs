//! stillwater-vision — classifies images for the blur filter. Runs as the
//! `stillwater` user, serves only the watcher over a Unix socket, keeps a
//! verdict cache, and never sees anything but downsized images.

mod cloud;
mod local;

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine as _;
use clap::Parser;
use sha2::{Digest, Sha256};
use stillwater_core::item::{ImageFilter, VisionBackend};
use stillwater_proto::vision::{FromVision, ToVision, VISION_SOCKET, Verdict};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{Semaphore, mpsc};
use tracing::{info, warn};

#[derive(Debug, Parser)]
#[command(version, about = "Stillwater's image classifier")]
struct Args {
    #[arg(long, default_value = VISION_SOCKET)]
    socket: PathBuf,
    #[arg(long, default_value = "/usr/local/share/stillwater/models/nsfw")]
    model_dir: PathBuf,
    #[arg(long, default_value = "/var/lib/stillwater-vision")]
    state_dir: PathBuf,
    #[arg(long)]
    stderr: bool,
    /// Time the local model on these images and exit.
    #[arg(long, num_args = 1..)]
    bench: Vec<PathBuf>,
}

const MAX_IMAGE_BYTES: usize = 2 << 20;
const MAX_QUEUE: usize = 64;
const CACHE_CAP: usize = 50_000;

#[derive(Default)]
struct Usage {
    day: String,
    cloud_calls: u32,
}

struct Service {
    config: Mutex<ImageFilter>,
    cache: Mutex<HashMap<String, f32>>,
    cache_dirty: Mutex<bool>,
    usage: Mutex<Usage>,
    local: Mutex<Option<Arc<local::LocalClassifier>>>,
    model_dir: PathBuf,
    /// One local inference at a time keeps the CPU (and battery) calm.
    local_slots: Semaphore,
    cloud_slots: Semaphore,
    queued: Mutex<usize>,
}

impl Service {
    fn local(&self) -> Result<Arc<local::LocalClassifier>> {
        let mut g = self.local.lock().map_err(|_| anyhow::anyhow!("poisoned"))?;
        if let Some(c) = g.as_ref() {
            return Ok(c.clone());
        }
        let t = Instant::now();
        let c = Arc::new(local::LocalClassifier::load(&self.model_dir)?);
        info!(ms = t.elapsed().as_millis() as u64, "local model loaded");
        *g = Some(c.clone());
        Ok(c)
    }

    fn take_cloud_budget(&self, limit: u32) -> bool {
        let today = jiff::Zoned::now().date().to_string();
        let Ok(mut u) = self.usage.lock() else {
            return false;
        };
        if u.day != today {
            u.day = today;
            u.cloud_calls = 0;
        }
        if limit != 0 && u.cloud_calls >= limit {
            return false;
        }
        u.cloud_calls += 1;
        true
    }

    async fn classify(self: &Arc<Self>, data: String) -> (Verdict, Option<f32>, bool) {
        let cfg = self.config.lock().map(|c| c.clone()).unwrap_or_default();
        if !cfg.enabled {
            return (Verdict::Skip, None, false);
        }
        if cfg.pause_on_battery && on_battery() {
            return (Verdict::Skip, None, false);
        }
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) else {
            return (Verdict::Retry, None, false);
        };
        if bytes.len() > MAX_IMAGE_BYTES {
            return (Verdict::Retry, None, false);
        }
        let key = format!(
            "{:?}:{}:{:x}",
            cfg.backend,
            cfg.model,
            Sha256::digest(&bytes)
        );
        let verdict = |s: f32| {
            if s * 100.0 >= f32::from(cfg.threshold) {
                Verdict::Blur
            } else {
                Verdict::Show
            }
        };
        if let Some(s) = self.cache.lock().ok().and_then(|c| c.get(&key).copied()) {
            return (verdict(s), Some(s), true);
        }
        {
            let Ok(mut q) = self.queued.lock() else {
                return (Verdict::Retry, None, false);
            };
            if *q >= MAX_QUEUE {
                return (Verdict::Retry, None, false);
            }
            *q += 1;
        }
        let result = self.run_backend(&cfg, bytes, data).await;
        if let Ok(mut q) = self.queued.lock() {
            *q -= 1;
        }
        match result {
            Ok(s) => {
                if let Ok(mut c) = self.cache.lock() {
                    if c.len() >= CACHE_CAP {
                        c.clear();
                    }
                    c.insert(key, s);
                }
                if let Ok(mut d) = self.cache_dirty.lock() {
                    *d = true;
                }
                (verdict(s), Some(s), false)
            }
            Err(e) => {
                warn!(error = %e, "classification failed");
                (Verdict::Retry, None, false)
            }
        }
    }

    async fn run_backend(
        self: &Arc<Self>,
        cfg: &ImageFilter,
        bytes: Vec<u8>,
        b64: String,
    ) -> Result<f32> {
        if cfg.backend == VisionBackend::Local {
            let _permit = self.local_slots.acquire().await?;
            let me = self.clone();
            return tokio::task::spawn_blocking(move || {
                let img = image::load_from_memory(&bytes)
                    .context("decoding image")?
                    .to_rgb8();
                me.local()?.classify(&img)
            })
            .await?;
        }
        if !self.take_cloud_budget(cfg.daily_cloud_limit) {
            anyhow::bail!("daily cloud limit reached");
        }
        let key = api_key().context("no API key set (Settings → Image filter)")?;
        let _permit = self.cloud_slots.acquire().await?;
        let (backend, model) = (cfg.backend, cfg.model.clone());
        // Re-encode anything that is not JPEG so every backend gets JPEG.
        let jpeg_b64 = if bytes.starts_with(&[0xFF, 0xD8]) {
            b64
        } else {
            let img = image::load_from_memory(&bytes)?.to_rgb8();
            let mut out = Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Jpeg)?;
            base64::engine::general_purpose::STANDARD.encode(out.into_inner())
        };
        tokio::task::spawn_blocking(move || cloud::classify(backend, &model, &key, &jpeg_b64))
            .await?
    }

    fn save_cache(&self, dir: &Path) {
        let dirty = self
            .cache_dirty
            .lock()
            .is_ok_and(|mut d| std::mem::replace(&mut *d, false));
        if !dirty {
            return;
        }
        let Ok(c) = self.cache.lock() else { return };
        let Ok(json) = serde_json::to_vec(&*c) else {
            return;
        };
        drop(c);
        let tmp = dir.join("cache.json.tmp");
        if std::fs::write(&tmp, json)
            .and_then(|()| std::fs::rename(&tmp, dir.join("cache.json")))
            .is_err()
        {
            warn!("could not save the verdict cache");
        }
    }
}

/// The API key from systemd's credential store (root-owned file, passed
/// with `LoadCredential=`), or `STILLWATER_VISION_KEY` for testing.
fn api_key() -> Option<String> {
    if let Some(dir) = std::env::var_os("CREDENTIALS_DIRECTORY")
        && let Ok(k) = std::fs::read_to_string(Path::new(&dir).join("api-key"))
        && !k.trim().is_empty()
    {
        return Some(k.trim().to_owned());
    }
    std::env::var("STILLWATER_VISION_KEY")
        .ok()
        .filter(|k| !k.is_empty())
}

/// True when running on battery: some battery exists and no mains supply
/// is online.
fn on_battery() -> bool {
    let Ok(rd) = std::fs::read_dir("/sys/class/power_supply") else {
        return false;
    };
    let mut battery = false;
    for e in rd.flatten() {
        let p = e.path();
        let kind = std::fs::read_to_string(p.join("type")).unwrap_or_default();
        match kind.trim() {
            "Mains" | "USB"
                if std::fs::read_to_string(p.join("online")).is_ok_and(|o| o.trim() == "1") =>
            {
                return false;
            }
            "Battery" => battery = true,
            _ => {}
        }
    }
    battery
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
            .with(j.with_syslog_identifier("stillwater-vision".into()))
            .init(),
        None => reg
            .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
            .init(),
    }
}

fn bench(model_dir: &Path, images: &[PathBuf]) -> Result<()> {
    let t = Instant::now();
    let c = local::LocalClassifier::load(model_dir)?;
    println!("model loaded in {:?}", t.elapsed());
    for p in images {
        let img = image::open(p)?.to_rgb8();
        let t = Instant::now();
        let mut s = 0.0;
        for _ in 0..5 {
            s = c.classify(&img)?;
        }
        println!(
            "{}: unsafe {:.3}, {:?} per image",
            p.display(),
            s,
            t.elapsed() / 5
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    if !args.bench.is_empty() {
        return bench(&args.model_dir, &args.bench);
    }
    init_logging(args.stderr);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(args))
}

async fn run(args: Args) -> Result<()> {
    let cache: HashMap<String, f32> = std::fs::read(args.state_dir.join("cache.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    info!(cached = cache.len(), "stillwater-vision started");
    let svc = Arc::new(Service {
        config: Mutex::new(ImageFilter::default()),
        cache: Mutex::new(cache),
        cache_dirty: Mutex::new(false),
        usage: Mutex::new(Usage::default()),
        local: Mutex::new(None),
        model_dir: args.model_dir.clone(),
        local_slots: Semaphore::new(1),
        cloud_slots: Semaphore::new(4),
        queued: Mutex::new(0),
    });
    if args.socket.exists() {
        std::fs::remove_file(&args.socket)?;
    }
    let listener = UnixListener::bind(&args.socket)
        .with_context(|| format!("binding {}", args.socket.display()))?;
    let me = nix_uid();
    {
        let (svc, dir) = (svc.clone(), args.state_dir.clone());
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(60));
            loop {
                t.tick().await;
                svc.save_cache(&dir);
            }
        });
    }
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        tokio::select! {
            conn = listener.accept() => {
                let Ok((stream, _)) = conn else { continue };
                if stream.peer_cred().map(|c| c.uid()).ok() != Some(me) {
                    warn!("rejected a connection from another user");
                    continue;
                }
                tokio::spawn(serve(stream, svc.clone()));
            }
            _ = term.recv() => {
                svc.save_cache(&args.state_dir);
                return Ok(());
            }
        }
    }
}

fn nix_uid() -> u32 {
    // Our uid from /proc (avoids a libc call and the unsafe it needs).
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("Uid:")?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            })
        })
        .unwrap_or(u32::MAX)
}

async fn serve(stream: tokio::net::UnixStream, svc: Arc<Service>) {
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r.take(u64::MAX)).lines();
    let (tx, mut rx) = mpsc::unbounded_channel::<FromVision>();
    loop {
        tokio::select! {
            out = rx.recv() => {
                let Some(m) = out else { break };
                let Ok(mut line) = serde_json::to_vec(&m) else { continue };
                line.push(b'\n');
                if w.write_all(&line).await.is_err() { break; }
            }
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { break };
                match serde_json::from_str::<ToVision>(&line) {
                    Ok(ToVision::Configure { config }) => {
                        info!(enabled = config.enabled, backend = ?config.backend, "configured");
                        if let Ok(mut c) = svc.config.lock() { *c = config; }
                    }
                    Ok(ToVision::Classify { id, data }) => {
                        let (svc, tx) = (svc.clone(), tx.clone());
                        tokio::spawn(async move {
                            let (verdict, score, cached) = svc.classify(data).await;
                            let _ = tx.send(FromVision::Result { id, verdict, score, cached });
                        });
                    }
                    Err(e) => warn!(error = %e, "bad message"),
                }
            }
        }
    }
}
