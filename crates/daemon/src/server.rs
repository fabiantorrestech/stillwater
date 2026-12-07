//! The control socket: newline-delimited JSON, peer-credential checked.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use stillwater_proto::{ErrorCode, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;
use tracing::{debug, warn};

use crate::daemon::Daemon;

/// Longest accepted request line.
// Big enough for a backup with many rules (dates, long site lists).
const MAX_LINE: usize = 8 * 1024 * 1024;

pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    let l = UnixListener::bind(path)?;
    // Anyone may connect; who they are is checked per connection.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(l)
}

pub async fn serve(listener: UnixListener, daemon: Arc<Mutex<Daemon>>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let d = daemon.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_conn(stream, d).await {
                        debug!(error = %e, "connection ended");
                    }
                });
            }
            Err(e) => {
                warn!(error = %e, "accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
}

async fn handle_conn(stream: UnixStream, daemon: Arc<Mutex<Daemon>>) -> std::io::Result<()> {
    let uid = stream.peer_cred().map(|c| c.uid()).ok();
    let owner = daemon.lock().await.owner_uid();
    let allowed = matches!(uid, Some(u) if u == 0 || u == owner);
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r.take(64 * 1024 * 1024)).lines();
    while let Some(line) = lines.next_line().await? {
        let resp = if !allowed {
            Response::err(
                ErrorCode::PermissionDenied,
                "only root and the owner account may use Stillwater",
            )
        } else if line.len() > MAX_LINE {
            Response::err(ErrorCode::BadRequest, "request too large")
        } else {
            match serde_json::from_str::<Request>(&line) {
                Ok(req) => daemon.lock().await.handle(req),
                Err(e) => Response::err(ErrorCode::BadRequest, format!("malformed request: {e}")),
            }
        };
        let mut out = serde_json::to_vec(&resp).unwrap_or_else(|_| {
            b"{\"result\":\"error\",\"code\":\"internal\",\"message\":\"encode\"}".to_vec()
        });
        out.push(b'\n');
        w.write_all(&out).await?;
    }
    Ok(())
}
