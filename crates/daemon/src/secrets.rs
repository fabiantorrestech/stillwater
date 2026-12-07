//! The friend password: stored only as an Argon2id hash, with a persisted
//! back-off after wrong guesses.

use std::path::{Path, PathBuf};

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use jiff::{SignedDuration, Timestamp};
use rand::Rng;
use rand::distr::Alphanumeric;
use serde::{Deserialize, Serialize};
use stillwater_sys::fsutil::atomic_write;

/// The friend password must be longer than 16 characters.
pub const MIN_FRIEND_PASSWORD_CHARS: usize = 17;
pub const MAX_FRIEND_PASSWORD_CHARS: usize = 1024;
pub const GENERATED_LENGTHS: [u16; 3] = [32, 64, 128];
/// Wrong guesses allowed before the back-off starts.
const FREE_ATTEMPTS: u32 = 3;
const MAX_BACKOFF_SECS: i64 = 3600;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("the friend password must be at least {MIN_FRIEND_PASSWORD_CHARS} characters")]
    TooShort,
    #[error("the friend password is too long")]
    TooLong,
    #[error("generated passwords are 32, 64 or 128 characters")]
    BadLength,
    #[error("no friend password is set")]
    NotSet,
    #[error("wrong friend password")]
    Wrong,
    #[error("too many wrong attempts; try again after {0}")]
    LockedOut(Timestamp),
    #[error("could not store the friend password: {0}")]
    Io(#[from] std::io::Error),
    #[error("password hashing failed: {0}")]
    Hash(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FriendFile {
    #[serde(default)]
    phc: Option<String>,
    #[serde(default)]
    failures: u32,
    #[serde(default)]
    locked_out_until: Option<Timestamp>,
}

#[derive(Debug)]
pub struct FriendSecret {
    path: PathBuf,
    data: FriendFile,
}

impl FriendSecret {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("friend.json");
        let data = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self { path, data }
    }

    fn save(&self) -> Result<(), SecretError> {
        let bytes =
            serde_json::to_vec_pretty(&self.data).map_err(|e| SecretError::Hash(e.to_string()))?;
        atomic_write(&self.path, &bytes, 0o600)?;
        Ok(())
    }

    pub fn is_set(&self) -> bool {
        self.data.phc.is_some()
    }

    pub fn locked_out_until(&self, now: Timestamp) -> Option<Timestamp> {
        self.data.locked_out_until.filter(|t| *t > now)
    }

    pub fn set(&mut self, password: &str) -> Result<(), SecretError> {
        let n = password.chars().count();
        if n < MIN_FRIEND_PASSWORD_CHARS {
            return Err(SecretError::TooShort);
        }
        if n > MAX_FRIEND_PASSWORD_CHARS {
            return Err(SecretError::TooLong);
        }
        let mut salt_bytes = [0u8; 16];
        rand::rng().fill(&mut salt_bytes);
        let salt =
            SaltString::encode_b64(&salt_bytes).map_err(|e| SecretError::Hash(e.to_string()))?;
        let phc = Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map_err(|e| SecretError::Hash(e.to_string()))?
            .to_string();
        self.data = FriendFile {
            phc: Some(phc),
            failures: 0,
            locked_out_until: None,
        };
        self.save()
    }

    pub fn generate(length: u16) -> Result<String, SecretError> {
        if !GENERATED_LENGTHS.contains(&length) {
            return Err(SecretError::BadLength);
        }
        Ok(rand::rng()
            .sample_iter(Alphanumeric)
            .take(usize::from(length))
            .map(char::from)
            .collect())
    }

    /// Check a guess, applying and persisting the back-off.
    /// Argon2id hash (PHC string) of a password.
    pub fn hash(password: &str) -> Result<String, SecretError> {
        let mut salt_bytes = [0u8; 16];
        rand::rng().fill(&mut salt_bytes);
        let salt =
            SaltString::encode_b64(&salt_bytes).map_err(|e| SecretError::Hash(e.to_string()))?;
        Ok(Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map_err(|e| SecretError::Hash(e.to_string()))?
            .to_string())
    }

    /// Whether a PHC string is one this daemon makes (Argon2id with the
    /// default cost). Anything else could be made costly enough to stall
    /// the daemon while it is checked.
    pub fn is_our_hash(phc: &str) -> bool {
        let d = argon2::Params::default();
        PasswordHash::new(phc).is_ok_and(|p| {
            p.algorithm.as_str() == "argon2id"
                && argon2::Params::try_from(&p).is_ok_and(|q| {
                    q.m_cost() == d.m_cost() && q.t_cost() == d.t_cost() && q.p_cost() == d.p_cost()
                })
        })
    }

    /// Check a password against a PHC string.
    pub fn matches(phc: &str, guess: &str) -> bool {
        if !Self::is_our_hash(phc) {
            return false;
        }
        PasswordHash::new(phc).is_ok_and(|p| {
            Argon2::default()
                .verify_password(guess.as_bytes(), &p)
                .is_ok()
        })
    }

    pub fn verify(&mut self, guess: &str, now: Timestamp) -> Result<(), SecretError> {
        let phc = self.data.phc.clone().ok_or(SecretError::NotSet)?;
        if let Some(t) = self.locked_out_until(now) {
            return Err(SecretError::LockedOut(t));
        }
        let parsed = PasswordHash::new(&phc).map_err(|e| SecretError::Hash(e.to_string()))?;
        if Argon2::default()
            .verify_password(guess.as_bytes(), &parsed)
            .is_ok()
        {
            self.data.failures = 0;
            self.data.locked_out_until = None;
            self.save()?;
            return Ok(());
        }
        self.data.failures = self.data.failures.saturating_add(1);
        if self.data.failures >= FREE_ATTEMPTS {
            let exp = (self.data.failures - FREE_ATTEMPTS).min(12);
            let secs = (30_i64 << exp).min(MAX_BACKOFF_SECS);
            self.data.locked_out_until = now.checked_add(SignedDuration::from_secs(secs)).ok();
        }
        self.save()?;
        Err(SecretError::Wrong)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    #[test]
    fn length_rules() -> Result<(), SecretError> {
        let d = tempfile::tempdir()?;
        let mut f = FriendSecret::load(d.path());
        assert!(matches!(
            f.set("sixteen-chars-xx"),
            Err(SecretError::TooShort)
        ));
        f.set("seventeen-chars-x")?;
        assert!(f.is_set());
        for len in GENERATED_LENGTHS {
            assert_eq!(FriendSecret::generate(len)?.len(), usize::from(len));
        }
        assert!(FriendSecret::generate(16).is_err());
        Ok(())
    }

    #[test]
    fn verify_and_backoff_persist() -> Result<(), SecretError> {
        let d = tempfile::tempdir()?;
        let mut f = FriendSecret::load(d.path());
        let pw = FriendSecret::generate(32)?;
        f.set(&pw)?;
        assert!(f.verify(&pw, t(0)).is_ok());
        for _ in 0..3 {
            assert!(matches!(f.verify("nope", t(1)), Err(SecretError::Wrong)));
        }
        // Now locked out, even for the right password, and across reloads.
        let mut g = FriendSecret::load(d.path());
        assert!(matches!(
            g.verify(&pw, t(2)),
            Err(SecretError::LockedOut(_))
        ));
        assert!(g.verify(&pw, t(100)).is_ok());
        Ok(())
    }
}
