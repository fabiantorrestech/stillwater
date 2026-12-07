//! WebSocket server for the browser extensions (`ws://127.0.0.1:47600`).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use rand::Rng;
use stillwater_core::engine::PageVerdict;
use stillwater_proto::ext::{FromExt, ToExt};
use stillwater_proto::watch::FromWatch;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tracing::{debug, info, warn};

use crate::policy::Policy;

/// The last "active tab" report from a browser.
#[derive(Debug, Clone)]
pub struct ActiveTab {
    pub url: Option<String>,
    pub title: Option<String>,
    pub audible: bool,
    pub focused: bool,
    pub private: bool,
    pub at: Instant,
}

#[derive(Debug)]
pub struct Conn {
    pub browser: String,
    pub version: String,
    pub incognito_allowed: bool,
    pub install_type: String,
    pub peer_port: u16,
    /// Browser process the daemon attested for this connection.
    pub pid: Option<i32>,
    pub attested_browser: Option<String>,
    pub active: Option<ActiveTab>,
    pub last_seen: Instant,
    pending_nonce: Option<String>,
    pub tx: mpsc::UnboundedSender<ToExt>,
}

#[derive(Debug, Default)]
pub struct Hub {
    pub conns: HashMap<u64, Conn>,
    next: u64,
    /// Images sent to stillwater-vision, by forwarding id.
    pub pending_images: HashMap<u64, crate::vision::Pending>,
    next_image: u64,
    pub vision_tx: Option<mpsc::Sender<(u64, String)>>,
    /// To the daemon (gentle-prompt sessions).
    pub daemon_tx: Option<mpsc::Sender<FromWatch>>,
    /// Session requests waiting for the daemon: forwarding id → (conn, req).
    pending_sessions: HashMap<u64, (u64, u64)>,
    next_session: u64,
}

pub type SharedHub = Arc<Mutex<Hub>>;
pub type SharedPolicy = Arc<Mutex<Policy>>;

impl Hub {
    pub fn broadcast(&self, msg: &ToExt) {
        for c in self.conns.values() {
            let _ = c.tx.send(msg.clone());
        }
    }

    /// Pass the daemon's answer to a session request back to its page.
    pub fn session_result(&mut self, fid: u64, ok: bool, message: String) {
        if let Some((conn, req)) = self.pending_sessions.remove(&fid)
            && let Some(c) = self.conns.get(&conn)
        {
            let _ = c.tx.send(ToExt::SessionResult { req, ok, message });
        }
    }

    /// Record the daemon's answer about which process owns a peer port.
    pub fn attest(&mut self, port: u16, pid: Option<i32>, browser: Option<&str>) {
        for c in self.conns.values_mut().filter(|c| c.peer_port == port) {
            c.pid = pid;
            c.attested_browser = browser.map(str::to_owned);
        }
    }
}

fn origin_ok(origin: &str) -> bool {
    origin.starts_with("chrome-extension://") || origin.starts_with("moz-extension://")
}

pub async fn serve(
    port: u16,
    hub: SharedHub,
    policy: SharedPolicy,
    to_daemon: mpsc::Sender<FromWatch>,
) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    info!(port, "extension server listening");
    loop {
        let (stream, peer) = listener.accept().await?;
        let (hub, policy, to_daemon) = (hub.clone(), policy.clone(), to_daemon.clone());
        tokio::spawn(async move {
            if let Err(e) = handle(stream, peer, hub, policy, to_daemon).await {
                debug!(error = %e, "extension connection closed");
            }
        });
    }
}

fn rules_msg(p: &Policy) -> ToExt {
    ToExt::Rules {
        rev: p.rev,
        rules: p.dnr_rules(),
        fail_closed: p.fail_closed(),
    }
}

#[allow(clippy::too_many_lines)]
async fn handle(
    stream: TcpStream,
    peer: SocketAddr,
    hub: SharedHub,
    policy: SharedPolicy,
    to_daemon: mpsc::Sender<FromWatch>,
) -> anyhow::Result<()> {
    if !peer.ip().is_loopback() {
        return Ok(());
    }
    let mut origin = String::new();
    let ws = tokio_tungstenite::accept_hdr_async(
        stream,
        |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            let o = req
                .headers()
                .get("origin")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            if origin_ok(&o) {
                origin = o;
                Ok(resp)
            } else {
                let mut r = ErrorResponse::new(Some("forbidden origin".into()));
                *r.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN;
                Err(r)
            }
        },
    )
    .await?;
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ToExt>();
    let id = {
        let mut h = hub.lock().map_err(|_| anyhow::anyhow!("hub poisoned"))?;
        h.next += 1;
        let id = h.next;
        h.conns.insert(
            id,
            Conn {
                browser: String::new(),
                version: String::new(),
                incognito_allowed: false,
                install_type: String::new(),
                peer_port: peer.port(),
                pid: None,
                attested_browser: None,
                active: None,
                last_seen: Instant::now(),
                pending_nonce: None,
                tx: tx.clone(),
            },
        );
        id
    };
    info!(id, %origin, "extension connected");
    // Ask the daemon who is on the other end.
    let _ = to_daemon
        .send(FromWatch::WhoOwnsPort { port: peer.port() })
        .await;

    let mut ping = tokio::time::interval(Duration::from_secs(5));
    let result: anyhow::Result<()> = async {
        loop {
            tokio::select! {
                out = rx.recv() => {
                    let Some(m) = out else { break };
                    sink.send(Message::text(serde_json::to_string(&m)?)).await?;
                }
                _ = ping.tick() => {
                    let nonce: String = rand::rng().sample_iter(rand::distr::Alphanumeric).take(16).map(char::from).collect();
                    if let Ok(mut h) = hub.lock() && let Some(c) = h.conns.get_mut(&id) {
                        c.pending_nonce = Some(nonce.clone());
                    }
                    sink.send(Message::text(serde_json::to_string(&ToExt::Ping { nonce })?)).await?;
                }
                msg = stream.next() => {
                    let Some(msg) = msg else { break };
                    let text = match msg? {
                        Message::Text(t) => t,
                        Message::Close(_) => break,
                        _ => continue,
                    };
                    if text.len() > 64 * 1024 {
                        continue;
                    }
                    let Ok(m) = serde_json::from_str::<FromExt>(&text) else {
                        warn!(id, "bad message from extension");
                        continue;
                    };
                    let reply = on_message(id, m, &hub, &policy);
                    for r in reply {
                        sink.send(Message::text(serde_json::to_string(&r)?)).await?;
                    }
                }
            }
        }
        Ok(())
    }
    .await;
    if let Ok(mut h) = hub.lock() {
        h.conns.remove(&id);
        h.pending_images.retain(|_, p| p.conn != id);
        h.pending_sessions.retain(|_, (c, _)| *c != id);
    }
    info!(id, "extension disconnected");
    result
}

#[allow(clippy::too_many_lines)] // one arm per message
fn on_message(id: u64, m: FromExt, hub: &SharedHub, policy: &SharedPolicy) -> Vec<ToExt> {
    let Ok(mut h) = hub.lock() else { return vec![] };
    let Some(c) = h.conns.get_mut(&id) else {
        return vec![];
    };
    c.last_seen = Instant::now();
    match m {
        FromExt::Hello {
            browser,
            version,
            incognito_allowed,
            install_type,
        } => {
            info!(id, %browser, %version, incognito_allowed, %install_type, "extension hello");
            c.browser = browser.chars().take(32).collect();
            c.version = version.chars().take(32).collect();
            c.incognito_allowed = incognito_allowed;
            c.install_type = install_type.chars().take(32).collect();
            drop(h);
            let Ok(p) = policy.lock() else { return vec![] };
            vec![
                rules_msg(&p),
                ToExt::Features {
                    features: p.features(),
                },
                ToExt::Recheck,
            ]
        }
        FromExt::Check {
            req,
            url,
            title,
            channel,
        } => {
            drop(h);
            let Ok(p) = policy.lock() else { return vec![] };
            match p.verdict(&url, title.as_deref(), channel) {
                PageVerdict::Block { item } => vec![ToExt::Verdict {
                    req,
                    block: true,
                    page: p.block_page(item),
                }],
                _ => vec![ToExt::Verdict {
                    req,
                    block: false,
                    page: None,
                }],
            }
        }
        FromExt::Active {
            url,
            title,
            audible,
            focused,
            incognito_allowed,
            private,
        } => {
            c.incognito_allowed = incognito_allowed;
            c.active = Some(ActiveTab {
                url,
                title,
                audible,
                focused,
                private,
                at: Instant::now(),
            });
            vec![]
        }
        FromExt::Image { req, data } => {
            drop(h);
            let Ok(mut h) = hub.lock() else { return vec![] };
            let retry = vec![ToExt::ImageVerdict {
                req,
                verdict: stillwater_proto::vision::Verdict::Retry,
            }];
            if data.len() > 3 << 20 || h.pending_images.len() >= 256 {
                return retry;
            }
            let Some(tx) = h.vision_tx.clone() else {
                return retry;
            };
            h.next_image += 1;
            let fid = h.next_image;
            if tx.try_send((fid, data)).is_err() {
                return retry;
            }
            h.pending_images
                .insert(fid, crate::vision::Pending { conn: id, req });
            vec![]
        }
        FromExt::OpenPrompt { item } => {
            if let Some(tx) = &h.daemon_tx {
                let _ = tx.try_send(FromWatch::PromptOpened {
                    item: stillwater_core::item::ItemId(item),
                });
            }
            vec![]
        }
        FromExt::AskBreak { item } => {
            if let Some(tx) = &h.daemon_tx {
                let _ = tx.try_send(FromWatch::BreakAsked {
                    item: stillwater_core::item::ItemId(item),
                });
            }
            vec![]
        }
        FromExt::StartSession {
            req,
            item,
            minutes,
            intent,
        } => {
            let fail = |m: &str| {
                vec![ToExt::SessionResult {
                    req,
                    ok: false,
                    message: m.into(),
                }]
            };
            let Some(tx) = h.daemon_tx.clone() else {
                return fail("Stillwater is not connected");
            };
            if h.pending_sessions.len() >= 64 {
                return fail("too many requests");
            }
            h.next_session += 1;
            let fid = h.next_session;
            let msg = FromWatch::StartSession {
                fid,
                item: stillwater_core::item::ItemId(item),
                minutes,
                intent: intent.chars().take(200).collect(),
            };
            if tx.try_send(msg).is_err() {
                return fail("Stillwater is busy; try again");
            }
            h.pending_sessions.insert(fid, (id, req));
            vec![]
        }
        FromExt::Pong { nonce } => {
            if c.pending_nonce.as_deref() == Some(nonce.as_str()) {
                c.pending_nonce = None;
            }
            vec![]
        }
    }
}

/// Push fresh rules and a re-check request to every extension.
pub fn push_policy(hub: &SharedHub, policy: &SharedPolicy) {
    let (Ok(h), Ok(p)) = (hub.lock(), policy.lock()) else {
        return;
    };
    h.broadcast(&rules_msg(&p));
    h.broadcast(&ToExt::Features {
        features: p.features(),
    });
    h.broadcast(&ToExt::Recheck);
}
