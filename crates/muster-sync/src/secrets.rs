//! Credential storage (SPEC §9, §13.2 Secrets): tokens live in the macOS Keychain under service
//! `"muster"`, keyed per account (`github_<id>_token`), and are only ever handled as
//! [`SecretString`] (whose `Debug` / `Display` print `[REDACTED]`). They are never written to
//! `config.toml`, SQLite, logs or `--json` output.
//!
//! Implementations:
//!
//! - [`KeychainStore`]: production default (`keyring-core` + `apple-native-keyring-store`).
//! - [`MemoryStore`]: in-memory fake for tests.
//! - [`FileStore`] (only with the non-default `dev-fixtures` feature): a JSON file in a sandbox
//!   directory, selected with `MUSTER_SECRET_STORE=file:<path>`, so separate processes (CLI,
//!   daemon, TUI) share fake credentials during runtime checks without touching the Keychain.
//!
//! Release builds ignore `MUSTER_SECRET_STORE` entirely. `dev-fixtures` builds never fall back to
//! the Keychain implicitly: without the variable they use an empty in-memory store, and the
//! Keychain needs an explicit `MUSTER_SECRET_STORE=keychain`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use muster_core::SecretString;
use thiserror::Error;

/// Keychain service name shared by every Muster credential.
pub const SERVICE: &str = "muster";

/// Environment variable selecting a non-default store (`dev-fixtures` builds only).
pub const STORE_ENV: &str = "MUSTER_SECRET_STORE";

/// Keychain key for an account token: `<provider>_<account>_token`.
#[must_use]
pub fn token_key(provider: &str, account_id: &str) -> String {
    format!("{provider}_{account_id}_token")
}

/// Secret store failures (never carry secret values).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// The backing store cannot be reached (locked Keychain, unreadable file...).
    #[error("secret store unavailable: {0}")]
    Unavailable(String),
    /// The store holds something that is not a UTF-8 token.
    #[error("stored credential `{key}` is not valid UTF-8")]
    BadEncoding { key: String },
}

/// Health of the store itself (for `muster doctor` / `muster auth status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreHealth {
    /// `keychain`, `memory` or `file`.
    pub kind: &'static str,
    pub ok: bool,
    pub detail: String,
}

/// Credential store abstraction.
pub trait SecretStore: Send + Sync {
    /// `keychain`, `memory` or `file`.
    fn kind(&self) -> &'static str;
    /// Read a credential (`Ok(None)` when absent).
    fn get(&self, key: &str) -> Result<Option<SecretString>, SecretError>;
    /// Store a credential.
    fn set(&self, key: &str, value: &SecretString) -> Result<(), SecretError>;
    /// Delete a credential (absent is not an error).
    fn delete(&self, key: &str) -> Result<(), SecretError>;
    /// Store-level health without reading any credential.
    fn health(&self) -> StoreHealth;
}

impl std::fmt::Debug for dyn SecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretStore({})", self.kind())
    }
}

// ---------------------------------------------------------------------- memory

/// In-memory store (tests, and `dev-fixtures` builds without `MUSTER_SECRET_STORE`).
#[derive(Default)]
pub struct MemoryStore {
    map: Mutex<BTreeMap<String, SecretString>>,
}

impl std::fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<String> = self
            .map
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        f.debug_struct("MemoryStore").field("keys", &keys).finish()
    }
}

impl MemoryStore {
    /// Empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Store pre-filled with `(key, value)` pairs.
    #[must_use]
    pub fn with(entries: &[(&str, &str)]) -> Self {
        let s = Self::new();
        for (k, v) in entries {
            let _ = s.set(k, &SecretString::new(*v));
        }
        s
    }
}

impl SecretStore for MemoryStore {
    fn kind(&self) -> &'static str {
        "memory"
    }
    fn get(&self, key: &str) -> Result<Option<SecretString>, SecretError> {
        let map = self
            .map
            .lock()
            .map_err(|_| SecretError::Unavailable("poisoned".into()))?;
        Ok(map.get(key).cloned())
    }
    fn set(&self, key: &str, value: &SecretString) -> Result<(), SecretError> {
        self.map
            .lock()
            .map_err(|_| SecretError::Unavailable("poisoned".into()))?
            .insert(key.to_owned(), value.clone());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<(), SecretError> {
        self.map
            .lock()
            .map_err(|_| SecretError::Unavailable("poisoned".into()))?
            .remove(key);
        Ok(())
    }
    fn health(&self) -> StoreHealth {
        StoreHealth {
            kind: "memory",
            ok: true,
            detail: "in-memory store (test / dev build; nothing persists)".to_owned(),
        }
    }
}

// -------------------------------------------------------------------- keychain

/// macOS Keychain (legacy keychain via `apple-native-keyring-store`), service `"muster"`.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeychainStore;

#[cfg(target_os = "macos")]
impl KeychainStore {
    fn entry(key: &str) -> Result<keyring_core::Entry, SecretError> {
        let store = apple_native_keyring_store::keychain::Store::new()
            .map_err(|e| SecretError::Unavailable(e.to_string()))?;
        let store: Arc<keyring_core::CredentialStore> = store;
        keyring_core::Entry::new_in_store(&store, SERVICE, key)
            .map_err(|e| SecretError::Unavailable(e.to_string()))
    }
}

#[cfg(target_os = "macos")]
impl SecretStore for KeychainStore {
    fn kind(&self) -> &'static str {
        "keychain"
    }
    fn get(&self, key: &str) -> Result<Option<SecretString>, SecretError> {
        match Self::entry(key)?.get_password() {
            Ok(v) => Ok(Some(SecretString::new(v))),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(keyring_core::Error::BadEncoding(_)) => Err(SecretError::BadEncoding {
                key: key.to_owned(),
            }),
            Err(e) => Err(SecretError::Unavailable(e.to_string())),
        }
    }
    fn set(&self, key: &str, value: &SecretString) -> Result<(), SecretError> {
        Self::entry(key)?
            .set_password(value.expose())
            .map_err(|e| SecretError::Unavailable(e.to_string()))
    }
    fn delete(&self, key: &str) -> Result<(), SecretError> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::Unavailable(e.to_string())),
        }
    }
    fn health(&self) -> StoreHealth {
        // Store construction only; no credential is read (that could prompt).
        match apple_native_keyring_store::keychain::Store::new() {
            Ok(_) => StoreHealth {
                kind: "keychain",
                ok: true,
                detail: format!("macOS Keychain available (service \"{SERVICE}\")"),
            },
            Err(e) => StoreHealth {
                kind: "keychain",
                ok: false,
                detail: format!("macOS Keychain unavailable: {e}"),
            },
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl SecretStore for KeychainStore {
    fn kind(&self) -> &'static str {
        "keychain"
    }
    fn get(&self, _key: &str) -> Result<Option<SecretString>, SecretError> {
        Err(SecretError::Unavailable(
            "the macOS Keychain is not available on this platform".into(),
        ))
    }
    fn set(&self, _key: &str, _value: &SecretString) -> Result<(), SecretError> {
        self.get("").map(|_| ())
    }
    fn delete(&self, _key: &str) -> Result<(), SecretError> {
        self.get("").map(|_| ())
    }
    fn health(&self) -> StoreHealth {
        StoreHealth {
            kind: "keychain",
            ok: false,
            detail: "macOS Keychain not available on this platform".into(),
        }
    }
}

// ------------------------------------------------------------------------ file

/// Sandbox JSON file store for cross-process runtime checks (`dev-fixtures` only).
#[cfg(any(test, feature = "dev-fixtures"))]
#[derive(Debug, Clone)]
pub struct FileStore {
    path: std::path::PathBuf,
}

#[cfg(any(test, feature = "dev-fixtures"))]
impl FileStore {
    /// Store backed by `path` (created on first `set`).
    #[must_use]
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn read(&self) -> Result<BTreeMap<String, String>, SecretError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) if text.trim().is_empty() => Ok(BTreeMap::new()),
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| SecretError::Unavailable(format!("invalid secret file: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(SecretError::Unavailable(e.to_string())),
        }
    }

    fn write(&self, map: &BTreeMap<String, String>) -> Result<(), SecretError> {
        let text = serde_json::to_string_pretty(map)
            .map_err(|e| SecretError::Unavailable(e.to_string()))?;
        // Write a sibling temp file and rename it over the store, so a concurrent reader (another
        // process refreshing a rotating token) never sees a half-written file.
        let tmp = self
            .path
            .with_extension(format!("tmp{}", std::process::id()));
        // Owner-only (0600) from creation, whatever the umask (ticket 28 P-61).
        let write = || -> std::io::Result<()> {
            use std::io::Write as _;
            use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            f.write_all(text.as_bytes())?;
            f.sync_all()
        };
        write().map_err(|e| SecretError::Unavailable(e.to_string()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| SecretError::Unavailable(e.to_string()))
    }
}

#[cfg(any(test, feature = "dev-fixtures"))]
impl SecretStore for FileStore {
    fn kind(&self) -> &'static str {
        "file"
    }
    fn get(&self, key: &str) -> Result<Option<SecretString>, SecretError> {
        Ok(self.read()?.remove(key).map(SecretString::new))
    }
    fn set(&self, key: &str, value: &SecretString) -> Result<(), SecretError> {
        let mut m = self.read()?;
        m.insert(key.to_owned(), value.expose().to_owned());
        self.write(&m)
    }
    fn delete(&self, key: &str) -> Result<(), SecretError> {
        let mut m = self.read()?;
        if m.remove(key).is_some() {
            self.write(&m)?;
        }
        Ok(())
    }
    fn health(&self) -> StoreHealth {
        match self.read() {
            Ok(m) => StoreHealth {
                kind: "file",
                ok: true,
                detail: format!(
                    "dev file store {} ({} credential(s)); dev-fixtures build only",
                    self.path.display(),
                    m.len()
                ),
            },
            Err(e) => StoreHealth {
                kind: "file",
                ok: false,
                detail: e.to_string(),
            },
        }
    }
}

/// The store this process should use.
///
/// Release builds always use the Keychain. `dev-fixtures` builds honour
/// `MUSTER_SECRET_STORE` = `file:<path>` | `memory` | `keychain` and default to an empty
/// in-memory store so tests and sandboxes can never reach the real Keychain by accident.
#[must_use]
pub fn default_store() -> Arc<dyn SecretStore> {
    #[cfg(feature = "dev-fixtures")]
    {
        match std::env::var(STORE_ENV).ok().as_deref() {
            Some(v) if v.starts_with("file:") => {
                return Arc::new(FileStore::new(&v["file:".len()..]));
            }
            Some("keychain") => return Arc::new(KeychainStore),
            _ => return Arc::new(MemoryStore::new()),
        }
    }
    #[allow(unreachable_code)]
    Arc::new(KeychainStore)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_follow_spec_naming() {
        assert_eq!(token_key("github", "work"), "github_work_token");
    }

    #[test]
    fn memory_roundtrip_and_redaction() {
        let s = MemoryStore::new();
        s.set("fixture_a_token", &SecretString::new("tok-secret-1"))
            .unwrap();
        let got = s.get("fixture_a_token").unwrap().unwrap();
        assert_eq!(got.expose(), "tok-secret-1");
        assert!(!format!("{got:?} {got}").contains("tok-secret-1"));
        assert!(!format!("{s:?}").contains("tok-secret-1"));
        s.delete("fixture_a_token").unwrap();
        assert!(s.get("fixture_a_token").unwrap().is_none());
    }

    #[test]
    fn file_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let s = FileStore::new(&path);
        assert!(s.get("k").unwrap().is_none());
        s.set("k", &SecretString::new("v1")).unwrap();
        assert_eq!(
            FileStore::new(&path).get("k").unwrap().unwrap().expose(),
            "v1"
        );
        assert!(s.health().ok);
        assert!(!s.health().detail.contains("v1"));
        s.delete("k").unwrap();
        assert!(s.get("k").unwrap().is_none());
    }

    /// Ticket 28 P-61: the dev file store is owner-only (0600) whatever the umask, also when it
    /// replaces a file that was created world-readable.
    #[test]
    fn p61_file_store_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let s = FileStore::new(&path);
        s.set("k", &SecretString::new("v1")).unwrap();
        assert_eq!(mode(&path), 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        s.set("k", &SecretString::new("v2")).unwrap();
        assert_eq!(mode(&path), 0o600);
        s.delete("k").unwrap();
        assert_eq!(mode(&path), 0o600);
    }
}
