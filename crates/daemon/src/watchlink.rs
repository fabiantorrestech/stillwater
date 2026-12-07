//! The watcher link: pushes policy snapshots and display info, receives
//! usage, close requests and extension reports.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use stillwater_proto::watch::{FromWatch, ToWatch};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{Mutex, watch};
use tracing::{info, warn};

use crate::daemon::Daemon;

pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(l)
}

/// Serve one watcher at a time. `updates` carries the latest messages to
/// send (snapshot and display), coalesced.
pub async fn serve(
    listener: UnixListener,
    watcher_uid: u32,
    daemon: Arc<Mutex<Daemon>>,
    updates: watch::Receiver<Vec<ToWatch>>,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let uid = stream.peer_cred().map(|c| c.uid()).ok();
        if uid != Some(watcher_uid) {
            warn!(?uid, "rejected watcher connection from the wrong user");
            continue;
        }
        info!("watcher connected");
        daemon.lock().await.set_watcher_connected(true);
        let (r, mut w) = stream.into_split();
        let mut lines = BufReader::new(r.take(u64::MAX)).lines();
        let mut rx = updates.clone();
        rx.mark_changed();
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() { return; }
                    let msgs = rx.borrow_and_update().clone();
                    let mut ok = true;
                    for m in msgs {
                        let Ok(mut line) = serde_json::to_vec(&m) else { continue };
                        line.push(b'\n');
                        if w.write_all(&line).await.is_err() { ok = false; break; }
                    }
                    if !ok { break; }
                }
                line = lines.next_line() => {
                    match line {
                        Ok(Some(l)) if l.len() <= 1 << 20 => match serde_json::from_str::<FromWatch>(&l) {
                            Ok(msg) => {
                                let reply = daemon.lock().await.handle_watch(msg);
                                if let Some(r) = reply {
                                    let Ok(mut out) = serde_json::to_vec(&r) else { continue };
                                    out.push(b'\n');
                                    if w.write_all(&out).await.is_err() { break; }
                                }
                            }
                            Err(e) => warn!(error = %e, "bad message from watcher"),
                        },
                        _ => break,
                    }
                }
            }
        }
        warn!("watcher disconnected");
        daemon.lock().await.set_watcher_connected(false);
    }
}
