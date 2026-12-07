//! Link to stillwater-vision: forwards images from the extensions and
//! routes verdicts back. Reconnects by itself.

use std::path::PathBuf;
use std::time::Duration;

use stillwater_core::item::ImageFilter;
use stillwater_proto::ext::ToExt;
use stillwater_proto::vision::{FromVision, ToVision, Verdict};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::ws::SharedHub;

/// An image waiting for its verdict.
#[derive(Debug, Clone, Copy)]
pub struct Pending {
    pub conn: u64,
    pub req: u64,
}

pub async fn run(
    path: PathBuf,
    hub: SharedHub,
    mut images: mpsc::Receiver<(u64, String)>,
    config: watch::Receiver<ImageFilter>,
) {
    loop {
        let Ok(stream) = UnixStream::connect(&path).await else {
            // Answer queued images so blurred pictures can be retried later.
            while let Ok((id, _)) = images.try_recv() {
                answer(&hub, id, Verdict::Retry);
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        };
        info!("connected to stillwater-vision");
        let (r, mut w) = stream.into_split();
        let mut lines = BufReader::new(r).lines();
        let mut cfg = config.clone();
        cfg.mark_changed();
        let result: std::io::Result<()> = async {
            loop {
                tokio::select! {
                    changed = cfg.changed() => {
                        if changed.is_err() { return Ok(()); }
                        let c = cfg.borrow_and_update().clone();
                        send(&mut w, &ToVision::Configure { config: c }).await?;
                    }
                    img = images.recv() => {
                        let Some((id, data)) = img else { return Ok(()) };
                        send(&mut w, &ToVision::Classify { id, data }).await?;
                    }
                    line = lines.next_line() => {
                        let Some(line) = line? else { return Ok(()) };
                        match serde_json::from_str::<FromVision>(&line) {
                            Ok(FromVision::Result { id, verdict, .. }) => answer(&hub, id, verdict),
                            Err(e) => warn!(error = %e, "bad message from vision"),
                        }
                    }
                }
            }
        }
        .await;
        if let Err(e) = result {
            warn!(error = %e, "vision link lost");
        }
        // Whatever was in flight gets a retry.
        let ids: Vec<u64> = hub
            .lock()
            .map(|h| h.pending_images.keys().copied().collect())
            .unwrap_or_default();
        for id in ids {
            answer(&hub, id, Verdict::Retry);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn send(w: &mut tokio::net::unix::OwnedWriteHalf, m: &ToVision) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(m).map_err(std::io::Error::other)?;
    line.push(b'\n');
    w.write_all(&line).await
}

fn answer(hub: &SharedHub, id: u64, verdict: Verdict) {
    let Ok(mut h) = hub.lock() else { return };
    let Some(p) = h.pending_images.remove(&id) else {
        return;
    };
    if let Some(c) = h.conns.get(&p.conn) {
        let _ = c.tx.send(ToExt::ImageVerdict {
            req: p.req,
            verdict,
        });
    }
}
