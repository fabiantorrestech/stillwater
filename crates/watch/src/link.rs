//! Connection to stillwaterd (`/run/stillwater/watch.sock`).

use std::path::PathBuf;
use std::time::Duration;

use stillwater_proto::watch::{FromWatch, ToWatch};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Keep a connection to the daemon open forever. Incoming messages go to
/// `incoming`; messages from `outgoing` are sent.
pub async fn run(
    path: PathBuf,
    incoming: mpsc::Sender<ToWatch>,
    mut outgoing: mpsc::Receiver<FromWatch>,
) {
    loop {
        match UnixStream::connect(&path).await {
            Ok(s) => {
                info!("connected to stillwaterd");
                let (r, mut w) = s.into_split();
                let mut lines = BufReader::new(r).lines();
                loop {
                    tokio::select! {
                        line = lines.next_line() => match line {
                            Ok(Some(l)) => match serde_json::from_str::<ToWatch>(&l) {
                                Ok(m) => { if incoming.send(m).await.is_err() { return; } }
                                Err(e) => warn!(error = %e, "bad message from daemon"),
                            },
                            _ => break,
                        },
                        msg = outgoing.recv() => {
                            let Some(m) = msg else { return };
                            let Ok(mut out) = serde_json::to_vec(&m) else { continue };
                            out.push(b'\n');
                            if w.write_all(&out).await.is_err() { break; }
                        }
                    }
                }
                warn!("lost the daemon connection; retrying");
            }
            Err(e) => warn!(error = %e, "cannot reach stillwaterd; retrying"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
