//! Polls the X server once a second: the focused window, every client
//! window, and the time since the last user input.

use std::sync::mpsc;
use std::time::Duration;

use stillwater_core::apps::WindowInfo;
use tokio::sync::watch;
use tracing::{debug, info};
use x11rb::connection::Connection;
use x11rb::protocol::screensaver::ConnectionExt as _;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, Window,
};
use x11rb::rust_connection::RustConnection;

/// One X window as seen by the watcher.
#[derive(Debug, Clone, Default)]
pub struct Win {
    pub id: u32,
    pub info: WindowInfo,
}

#[derive(Debug, Clone, Default)]
pub struct XState {
    pub connected: bool,
    pub active: Option<Win>,
    pub windows: Vec<Win>,
    pub idle_ms: u64,
}

/// Commands to the X thread.
#[derive(Debug)]
pub enum XCmd {
    Minimize(u32),
    SetDisplay(Option<String>),
}

struct Atoms {
    active: Atom,
    client_list: Atom,
    wm_name: Atom,
    utf8: Atom,
    wm_pid: Atom,
    wm_change_state: Atom,
}

fn intern(c: &RustConnection, name: &str) -> anyhow::Result<Atom> {
    Ok(c.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

fn prop_u32s(c: &RustConnection, w: Window, prop: Atom, ty: impl Into<Atom>) -> Vec<u32> {
    c.get_property(false, w, prop, ty, 0, 4096)
        .ok()
        .and_then(|r| r.reply().ok())
        .and_then(|r| r.value32().map(Iterator::collect))
        .unwrap_or_default()
}

fn prop_string(c: &RustConnection, w: Window, prop: Atom, ty: impl Into<Atom>) -> Option<String> {
    let r = c
        .get_property(false, w, prop, ty, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    (!r.value.is_empty()).then(|| String::from_utf8_lossy(&r.value).into_owned())
}

fn describe(c: &RustConnection, a: &Atoms, w: Window) -> Win {
    let class = prop_string(c, w, AtomEnum::WM_CLASS.into(), AtomEnum::STRING)
        .map(|s| {
            s.split('\0')
                .rfind(|p| !p.is_empty())
                .unwrap_or("")
                .to_owned()
        })
        .unwrap_or_default();
    let title = prop_string(c, w, a.wm_name, a.utf8)
        .or_else(|| prop_string(c, w, AtomEnum::WM_NAME.into(), AtomEnum::STRING))
        .unwrap_or_default();
    let pid = prop_u32s(c, w, a.wm_pid, AtomEnum::CARDINAL)
        .first()
        .map(|p| *p as i32);
    Win {
        id: w,
        info: WindowInfo { class, title, pid },
    }
}

fn poll(c: &RustConnection, a: &Atoms, root: Window) -> XState {
    let active = prop_u32s(c, root, a.active, AtomEnum::WINDOW)
        .first()
        .copied()
        .filter(|w| *w != 0)
        .map(|w| describe(c, a, w));
    let windows = prop_u32s(c, root, a.client_list, AtomEnum::WINDOW)
        .into_iter()
        .map(|w| describe(c, a, w))
        .collect();
    let idle_ms = c
        .screensaver_query_info(root)
        .ok()
        .and_then(|r| r.reply().ok())
        .map_or(0, |r| u64::from(r.ms_since_user_input));
    XState {
        connected: true,
        active,
        windows,
        idle_ms,
    }
}

fn minimize(c: &RustConnection, a: &Atoms, root: Window, w: Window) {
    // ICCCM iconify request: WM_CHANGE_STATE with IconicState (3).
    let ev = ClientMessageEvent::new(32, w, a.wm_change_state, [3u32, 0, 0, 0, 0]);
    let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    let _ = c.send_event(false, root, mask, ev);
    let _ = c.flush();
}

/// Run the X polling loop on its own thread. It reconnects whenever the
/// display changes or the connection drops.
pub fn spawn(tx: watch::Sender<XState>, cmds: mpsc::Receiver<XCmd>) {
    std::thread::Builder::new()
        .name("x11".into())
        .spawn(move || {
            let mut display: Option<String> = None;
            loop {
                // Wait for a display.
                while display.is_none() {
                    tx.send_replace(XState::default());
                    match cmds.recv() {
                        Ok(XCmd::SetDisplay(d)) => display = d,
                        Ok(XCmd::Minimize(_)) => {}
                        Err(_) => return,
                    }
                }
                let Some(d) = display.clone() else { continue };
                let conn = RustConnection::connect(Some(&d));
                let (c, screen) = match conn {
                    Ok(x) => x,
                    Err(e) => {
                        debug!(error = %e, display = %d, "cannot connect to X yet");
                        tx.send_replace(XState::default());
                        if let Ok(XCmd::SetDisplay(nd)) = cmds.recv_timeout(Duration::from_secs(5))
                        {
                            display = nd;
                        }
                        continue;
                    }
                };
                let root = c.setup().roots[screen].root;
                let atoms = (|| -> anyhow::Result<Atoms> {
                    Ok(Atoms {
                        active: intern(&c, "_NET_ACTIVE_WINDOW")?,
                        client_list: intern(&c, "_NET_CLIENT_LIST")?,
                        wm_name: intern(&c, "_NET_WM_NAME")?,
                        utf8: intern(&c, "UTF8_STRING")?,
                        wm_pid: intern(&c, "_NET_WM_PID")?,
                        wm_change_state: intern(&c, "WM_CHANGE_STATE")?,
                    })
                })();
                let Ok(atoms) = atoms else { continue };
                info!(display = %d, "connected to X");
                'conn: loop {
                    tx.send_replace(poll(&c, &atoms, root));
                    if c.flush().is_err()
                        || c.get_input_focus()
                            .ok()
                            .and_then(|r| r.reply().ok())
                            .is_none()
                    {
                        info!("lost the X connection");
                        break 'conn;
                    }
                    let deadline = std::time::Instant::now() + Duration::from_secs(1);
                    while let Some(left) =
                        deadline.checked_duration_since(std::time::Instant::now())
                    {
                        match cmds.recv_timeout(left) {
                            Ok(XCmd::Minimize(w)) => minimize(&c, &atoms, root, w),
                            Ok(XCmd::SetDisplay(nd)) => {
                                if nd != display {
                                    display = nd;
                                    break 'conn;
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => break,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                    }
                }
                tx.send_replace(XState::default());
            }
        })
        .ok();
}
