//! Desktop notifications to the owner's session, sent from root.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

pub trait Notifier: Send {
    fn notify(&mut self, title: &str, body: &str, critical: bool);
    /// Like `notify`, but replaces the last notification sent with the same
    /// `key` instead of adding another one.
    fn notify_replacing(&mut self, key: &str, title: &str, body: &str, critical: bool) {
        let _ = key;
        self.notify(title, body, critical);
    }
}

/// Runs `notify-send` as the owner, on their session bus.
#[derive(Debug, Default)]
pub struct SessionNotifier {
    pub uid: u32,
    /// Notification ids by key, filled in as `notify-send` reports them.
    pub ids: Arc<Mutex<HashMap<String, u32>>>,
}

impl SessionNotifier {
    pub fn new(uid: u32) -> Self {
        Self {
            uid,
            ids: Arc::default(),
        }
    }

    fn send(&self, key: Option<&str>, title: &str, body: &str, critical: bool) {
        let Some(user) = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(self.uid))
            .ok()
            .flatten()
        else {
            return;
        };
        let bus = format!(
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{}/bus",
            self.uid
        );
        let mut cmd = Command::new("runuser");
        cmd.args([
            "-u",
            &user.name,
            "--",
            "env",
            &bus,
            "notify-send",
            "--app-name=Stillwater",
        ])
        .arg(if critical {
            "--icon=dialog-warning"
        } else {
            "--icon=stillwater"
        })
        .arg(if critical {
            "--urgency=critical"
        } else {
            "--urgency=normal"
        });
        let replace = key.and_then(|k| self.ids.lock().ok()?.get(k).copied());
        if let Some(id) = replace {
            cmd.arg(format!("--replace-id={id}"));
        }
        if key.is_some() {
            cmd.arg("--print-id");
        }
        let res = cmd
            .args(["--", title, body])
            .stdin(Stdio::null())
            .stdout(if key.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::null())
            .spawn();
        let Ok(child) = res else { return };
        let ids = Arc::clone(&self.ids);
        let key = key.map(str::to_owned);
        // Wait in the background (no zombies) and remember the id.
        std::thread::spawn(move || {
            let Ok(out) = child.wait_with_output() else {
                return;
            };
            let id = String::from_utf8_lossy(&out.stdout).trim().parse::<u32>();
            if let (Some(k), Ok(id)) = (key, id)
                && let Ok(mut m) = ids.lock()
            {
                m.insert(k, id);
            }
        });
    }
}

impl Notifier for SessionNotifier {
    fn notify(&mut self, title: &str, body: &str, critical: bool) {
        self.send(None, title, body, critical);
    }

    fn notify_replacing(&mut self, key: &str, title: &str, body: &str, critical: bool) {
        self.send(Some(key), title, body, critical);
    }
}

/// Records notifications (tests, unprivileged runs).
#[derive(Debug, Default)]
pub struct LogNotifier {
    pub sent: Vec<(String, String)>,
}

impl Notifier for LogNotifier {
    fn notify(&mut self, title: &str, body: &str, _critical: bool) {
        tracing::info!(title, body, "notification");
        self.sent.push((title.to_owned(), body.to_owned()));
    }
}
