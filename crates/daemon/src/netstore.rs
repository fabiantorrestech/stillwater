//! Saved networks ("Where" rules), encrypted at rest.
//!
//! `networks.enc` in the state directory holds what identifies each saved
//! network (Wi-Fi name and access-point MACs, or a wired gateway's MAC and
//! subnet) plus the last confirmed location. It is encrypted with
//! XChaCha20-Poly1305 under a random key in `secrets/networks.key` (0600,
//! root only). Items in `state.json` only name networks by opaque ids.
//!
//! Honest limits: the key lives on the same machine, next to the data. This
//! keeps the identifiers out of casual reads, copies of the state file and
//! accidental sharing; it does not protect against root, who can read the
//! key. No Wi-Fi passwords or other credentials are ever stored.
//!
//! In backups, networks are encrypted again under a key derived from a
//! backup password with Argon2id (see [`seal_with_password`]).

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use jiff::Timestamp;
use rand::Rng;
use serde::{Deserialize, Serialize};
use stillwater_core::place::NetworkId;
use stillwater_proto::SealedNetworks;
use stillwater_sys::fsutil::atomic_write;
use tracing::warn;

const FILE: &str = "networks.enc";
const KEY_FILE: &str = "secrets/networks.key";
const MAGIC: &[u8] = b"SWNET1\n";
const STORE_AAD: &[u8] = b"stillwater saved networks v1";
const BACKUP_AAD: &[u8] = b"stillwater backup networks v1";
/// Most saved networks.
pub const MAX_NETWORKS: usize = 64;
/// Most access points remembered per Wi-Fi network.
pub const MAX_BSSIDS: usize = 64;

/// Argon2id cost for backup passwords (64 MiB, 3 passes).
const BACKUP_M_COST: u32 = 64 * 1024;
const BACKUP_T_COST: u32 = 3;
const BACKUP_P_COST: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedNetwork {
    pub id: NetworkId,
    pub label: String,
    #[serde(flatten)]
    pub kind: SavedKind,
    pub saved_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedKind {
    /// Matches when the SSID is equal and the access point is one of
    /// `bssids` (so a hotspot renamed to the same SSID does not match).
    Wifi {
        ssid: String,
        bssids: BTreeSet<String>,
    },
    /// Matches when the default gateway has this MAC and sits in this
    /// subnet. The IP is kept for display.
    Wired {
        gateway_mac: String,
        gateway_ip: String,
        subnet: String,
    },
}

impl SavedNetwork {
    pub fn validate(&self) -> Result<(), String> {
        if !self.id.is_valid() {
            return Err(format!("invalid network id {:?}", self.id.0));
        }
        validate_label(&self.label)?;
        match &self.kind {
            SavedKind::Wifi { ssid, bssids } => {
                if ssid.is_empty() || ssid.len() > 64 {
                    return Err("a Wi-Fi name has 1–32 bytes".into());
                }
                if bssids.is_empty()
                    || bssids.len() > MAX_BSSIDS
                    || bssids
                        .iter()
                        .any(|b| stillwater_sys::netid::normalize_mac(b).as_ref() != Some(b))
                {
                    return Err("a Wi-Fi network needs its access points' MAC addresses".into());
                }
            }
            SavedKind::Wired {
                gateway_mac,
                gateway_ip,
                subnet,
            } => {
                if stillwater_sys::netid::normalize_mac(gateway_mac).as_ref() != Some(gateway_mac)
                    || gateway_ip.parse::<std::net::Ipv4Addr>().is_err()
                    || subnet.parse::<stillwater_sys::netid::Subnet>().is_err()
                {
                    return Err("a wired network needs a gateway MAC, IP and subnet".into());
                }
            }
        }
        Ok(())
    }

    /// Same physical network (ignoring id, label and date).
    pub fn same_place(&self, other: &Self) -> bool {
        self.kind == other.kind
    }
}

pub fn validate_label(label: &str) -> Result<(), String> {
    let n = label.chars().count();
    if label.trim() != label || n == 0 || n > 60 || label.chars().any(char::is_control) {
        return Err("a network's name must be 1–60 characters".into());
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetData {
    #[serde(default)]
    pub networks: Vec<SavedNetwork>,
    /// Saved networks matched at the last confirmed moment.
    #[serde(default)]
    pub last_confirmed: Option<BTreeSet<NetworkId>>,
}

#[derive(Debug)]
pub struct NetStore {
    dir: PathBuf,
    pub data: NetData,
    /// The file is there but couldn't be read for a reason that may pass
    /// (an I/O error, the key missing). It is left alone and never
    /// overwritten; rules that depend on networks are in force
    /// everywhere meanwhile.
    pub unavailable: bool,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn seal(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> io::Result<([u8; 24], Vec<u8>)> {
    let mut nonce = [0u8; 24];
    rand::rng().fill(&mut nonce[..]);
    let ct = XChaCha20Poly1305::new(Key::from_slice(key))
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad })
        .map_err(|_| io::Error::other("encryption failed"))?;
    Ok((nonce, ct))
}

fn open(key: &[u8; 32], aad: &[u8], nonce: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
    if nonce.len() != 24 {
        return None;
    }
    XChaCha20Poly1305::new(Key::from_slice(key))
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad })
        .ok()
}

impl NetStore {
    /// Load the saved networks. A file that cannot be read or decrypted is
    /// moved aside and the store starts empty: that is safe, because
    /// items whose networks are gone are in force everywhere (see
    /// `reconcile_places`).
    pub fn load(dir: &Path) -> Self {
        let mut s = Self {
            dir: dir.to_owned(),
            data: NetData::default(),
            unavailable: false,
        };
        match s.read() {
            Ok(Some(d)) => s.data = d,
            Ok(None) => {}
            // Damaged or undecryptable: it will never read, so move it aside.
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                warn!(error = %e, "saved networks unreadable; moved aside, starting without them");
                let path = s.dir.join(FILE);
                let _ = std::fs::rename(&path, s.dir.join(format!("{FILE}.unreadable")));
            }
            Err(e) => {
                warn!(error = %e, "saved networks can't be read right now; rules that use them apply everywhere");
                s.unavailable = true;
            }
        }
        s
    }

    fn read(&self) -> io::Result<Option<NetData>> {
        let bytes = match std::fs::read(self.dir.join(FILE)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_owned());
        let rest = bytes
            .strip_prefix(MAGIC)
            .ok_or_else(|| bad("not a networks file"))?;
        if rest.len() < 24 {
            return Err(bad("truncated"));
        }
        // Without its key the file can never be read again: damaged, not
        // a passing problem.
        let key = self.key(false).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                bad("its key is gone")
            } else {
                e
            }
        })?;
        let plain = open(&key, STORE_AAD, &rest[..24], &rest[24..])
            .ok_or_else(|| bad("cannot decrypt (wrong key or damaged file)"))?;
        serde_json::from_slice(&plain)
            .map(Some)
            .map_err(|e| bad(&e.to_string()))
    }

    fn key(&self, create: bool) -> io::Result<[u8; 32]> {
        let path = self.dir.join(KEY_FILE);
        match std::fs::read(&path) {
            Ok(b) => b
                .try_into()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad key file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound && create => {
                let mut key = [0u8; 32];
                rand::rng().fill(&mut key[..]);
                if let Some(parent) = path.parent() {
                    stillwater_sys::fsutil::ensure_dir(parent, 0o700)?;
                }
                atomic_write(&path, &key, 0o600)?;
                Ok(key)
            }
            Err(e) => Err(e),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        if self.unavailable {
            return Err(io::Error::other(
                "the saved networks can't be read right now, so they can't be changed",
            ));
        }
        let key = self.key(true)?;
        let plain = serde_json::to_vec(&self.data).map_err(io::Error::other)?;
        let (nonce, ct) = seal(&key, STORE_AAD, &plain)?;
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        atomic_write(&self.dir.join(FILE), &out, 0o600)
    }

    pub fn get(&self, id: &NetworkId) -> Option<&SavedNetwork> {
        self.data.networks.iter().find(|n| &n.id == id)
    }

    pub fn get_mut(&mut self, id: &NetworkId) -> Option<&mut SavedNetwork> {
        self.data.networks.iter_mut().find(|n| &n.id == id)
    }

    pub fn ids(&self) -> BTreeSet<NetworkId> {
        self.data.networks.iter().map(|n| n.id.clone()).collect()
    }

    /// A fresh id, not used yet.
    pub fn new_id(&self) -> NetworkId {
        loop {
            let mut b = [0u8; 8];
            rand::rng().fill(&mut b[..]);
            let id = NetworkId(format!("net-{}", hex(&b)));
            if self.get(&id).is_none() {
                return id;
            }
        }
    }
}

/// Why a sealed backup could not be opened.
#[derive(Debug, PartialEq, Eq)]
pub enum OpenError {
    Wrong,
    Bad(String),
}

fn derive(password: &str, salt: &[u8], m: u32, t: u32, p: u32) -> Result<[u8; 32], String> {
    let params = argon2::Params::new(m, t, p, Some(32)).map_err(|e| e.to_string())?;
    let mut key = [0u8; 32];
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .map_err(|e| e.to_string())?;
    Ok(key)
}

/// Encrypt `plain` for a backup under `password`.
pub fn seal_with_password(password: &str, plain: &[u8]) -> Result<SealedNetworks, String> {
    let mut salt = [0u8; 16];
    rand::rng().fill(&mut salt[..]);
    let key = derive(password, &salt, BACKUP_M_COST, BACKUP_T_COST, BACKUP_P_COST)?;
    let (nonce, ct) = seal(&key, BACKUP_AAD, plain).map_err(|e| e.to_string())?;
    Ok(SealedNetworks {
        kdf: "argon2id".into(),
        m_cost: BACKUP_M_COST,
        t_cost: BACKUP_T_COST,
        p_cost: BACKUP_P_COST,
        salt: hex(&salt),
        cipher: "xchacha20poly1305".into(),
        nonce: hex(&nonce),
        data: hex(&ct),
    })
}

/// Decrypt a backup's networks.
pub fn open_with_password(s: &SealedNetworks, password: &str) -> Result<Vec<u8>, OpenError> {
    let bad = |m: &str| OpenError::Bad(m.to_owned());
    if s.kdf != "argon2id" || s.cipher != "xchacha20poly1305" {
        return Err(bad("unknown encryption in this backup"));
    }
    // Only the settings `seal_with_password` writes: anything costlier
    // would tie the daemon up (a crafted backup).
    if s.m_cost != BACKUP_M_COST || s.t_cost != BACKUP_T_COST || s.p_cost != BACKUP_P_COST {
        return Err(bad("this backup's key settings are out of range"));
    }
    let salt = unhex(&s.salt).ok_or_else(|| bad("damaged backup (salt)"))?;
    let nonce = unhex(&s.nonce).ok_or_else(|| bad("damaged backup (nonce)"))?;
    let data = unhex(&s.data).ok_or_else(|| bad("damaged backup (data)"))?;
    let key = derive(password, &salt, s.m_cost, s.t_cost, s.p_cost).map_err(|e| bad(&e))?;
    open(&key, BACKUP_AAD, &nonce, &data).ok_or(OpenError::Wrong)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn wifi(id: &str) -> SavedNetwork {
        SavedNetwork {
            id: NetworkId(id.into()),
            label: "Home".into(),
            kind: SavedKind::Wifi {
                ssid: "HomeNet".into(),
                bssids: ["aa:bb:cc:dd:ee:01".to_owned()].into(),
            },
            saved_at: Timestamp::UNIX_EPOCH,
        }
    }

    #[test]
    fn store_is_encrypted_and_round_trips() -> io::Result<()> {
        let d = tempfile::tempdir()?;
        let mut s = NetStore::load(d.path());
        assert_eq!(s.data.networks, Vec::new());
        s.data.networks.push(wifi("net-1"));
        s.save()?;
        let raw = std::fs::read(d.path().join(FILE))?;
        let text = String::from_utf8_lossy(&raw);
        assert!(!text.contains("HomeNet") && !text.contains("aa:bb"));
        let mode = std::fs::metadata(d.path().join(KEY_FILE))?
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let again = NetStore::load(d.path());
        assert_eq!(again.data, s.data);
        // A lost key: unreadable, moved aside, empty (and safe).
        std::fs::remove_file(d.path().join(KEY_FILE))?;
        let lost = NetStore::load(d.path());
        assert_eq!(lost.data.networks, Vec::new());
        assert!(d.path().join(format!("{FILE}.unreadable")).exists());
        Ok(())
    }

    #[test]
    fn backup_sealing() {
        let sealed =
            seal_with_password("correct horse", b"[1,2,3]").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            open_with_password(&sealed, "correct horse").as_deref(),
            Ok(&b"[1,2,3]"[..])
        );
        assert_eq!(
            open_with_password(&sealed, "wrong horse"),
            Err(OpenError::Wrong)
        );
        let mut costly = sealed.clone();
        costly.m_cost = u32::MAX;
        assert!(matches!(
            open_with_password(&costly, "correct horse"),
            Err(OpenError::Bad(_))
        ));
        // Only exactly what export writes: a few more passes would already
        // hold the daemon for seconds per try.
        let mut slower = sealed;
        slower.t_cost = BACKUP_T_COST + 1;
        assert!(matches!(
            open_with_password(&slower, "correct horse"),
            Err(OpenError::Bad(_))
        ));
    }

    #[test]
    fn a_passing_read_error_keeps_the_file_and_refuses_changes() -> io::Result<()> {
        let d = tempfile::tempdir()?;
        // A directory where the file should be: reading fails, but not
        // because the file is damaged.
        std::fs::create_dir(d.path().join(FILE))?;
        let s = NetStore::load(d.path());
        assert!(s.unavailable);
        assert!(d.path().join(FILE).exists());
        assert!(!d.path().join(format!("{FILE}.unreadable")).exists());
        assert!(s.save().is_err());
        Ok(())
    }

    #[test]
    fn validation() {
        assert!(wifi("net-1").validate().is_ok());
        let mut w = wifi("net-1");
        if let SavedKind::Wifi { bssids, .. } = &mut w.kind {
            bssids.insert("AA:BB:CC:DD:EE:02".into());
        }
        assert!(w.validate().is_err());
        assert!(validate_label(" x").is_err());
        assert!(validate_label("Office").is_ok());
    }
}
