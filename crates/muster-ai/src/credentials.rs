//! AI credential resolution: env var > Keychain (`service = "muster"`,
//! `account = "ai_<id>_api_key"`; SPEC §10).
//!
//! Environment access goes through [`EnvSource`] so tests never read the real process
//! environment: production code passes [`ProcessEnv`], tests pass a [`MapEnv`].

use std::collections::BTreeMap;

use muster_core::SecretString;
use muster_sync::SecretStore;

use crate::preset::{AuthMode, ProviderSpec};

/// Keychain key for a provider's API key.
#[must_use]
pub fn secret_key(provider_id: &str) -> String {
    format!("ai_{provider_id}_api_key")
}

/// Injectable environment lookup.
pub trait EnvSource: Send + Sync + std::fmt::Debug {
    /// Non-empty value of `name`, if set.
    fn var(&self, name: &str) -> Option<SecretString>;
    /// Whether `name` is set (non-empty), without materialising the value.
    fn present(&self, name: &str) -> bool {
        self.var(name).is_some()
    }
}

/// The real process environment (production only).
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessEnv;

impl EnvSource for ProcessEnv {
    fn var(&self, name: &str) -> Option<SecretString> {
        std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| SecretString::new(v.trim().to_owned()))
    }
}

/// A fixed map (tests, and an empty environment for TUI snapshots).
#[derive(Default, Clone)]
pub struct MapEnv(BTreeMap<String, SecretString>);

impl std::fmt::Debug for MapEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MapEnv")
            .field(&self.0.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl MapEnv {
    /// Empty environment.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Environment with `(name, value)` pairs.
    #[must_use]
    pub fn with(pairs: &[(&str, &str)]) -> Self {
        Self(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), SecretString::new(*v)))
                .collect(),
        )
    }
}

impl EnvSource for MapEnv {
    fn var(&self, name: &str) -> Option<SecretString> {
        self.0.get(name).filter(|v| !v.is_empty()).cloned()
    }
}

/// Where a provider's credential comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialSource {
    /// Environment variable (name).
    Env(String),
    /// The secret store (`keychain`, or `file` / `memory` in dev builds).
    Store(&'static str),
    /// `auth = "none"`: no key needed.
    NotRequired,
    /// Nothing configured.
    Missing,
    /// The store failed (detail never contains a secret).
    Error(String),
}

impl CredentialSource {
    /// `true` when requests can be authenticated (or need no key).
    #[must_use]
    pub const fn is_usable(&self) -> bool {
        matches!(self, Self::Env(_) | Self::Store(_) | Self::NotRequired)
    }

    /// Short label for panels and `muster doctor` (`env`, `Keychain`, `none`...).
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Env(var) => format!("env ({var})"),
            Self::Store("keychain") => "Keychain".to_owned(),
            Self::Store(kind) => format!("{kind} store"),
            Self::NotRequired => "not required".to_owned(),
            Self::Missing => "none".to_owned(),
            Self::Error(e) => format!("error: {e}"),
        }
    }
}

/// A resolved credential.
#[derive(Debug, Clone)]
pub struct Credential {
    pub source: CredentialSource,
    pub key: Option<SecretString>,
}

/// Resolve the credential for `spec`: env var first, then the secret store.
#[must_use]
pub fn resolve(spec: &ProviderSpec, env: &dyn EnvSource, store: &dyn SecretStore) -> Credential {
    if spec.auth == AuthMode::None {
        return Credential {
            source: CredentialSource::NotRequired,
            key: None,
        };
    }
    if let Some(var) = &spec.env_var
        && let Some(key) = env.var(var)
    {
        return Credential {
            source: CredentialSource::Env(var.clone()),
            key: Some(key),
        };
    }
    match store.get(&secret_key(&spec.id)) {
        Ok(Some(key)) if !key.is_empty() => Credential {
            source: CredentialSource::Store(store.kind()),
            key: Some(key),
        },
        Ok(_) => Credential {
            source: CredentialSource::Missing,
            key: None,
        },
        Err(e) => Credential {
            source: CredentialSource::Error(e.to_string()),
            key: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::builtin;
    use muster_sync::secrets::MemoryStore;

    #[test]
    fn env_beats_store_and_keys_follow_spec_naming() {
        assert_eq!(secret_key("anthropic"), "ai_anthropic_api_key");
        let spec = builtin("anthropic").unwrap();
        let store = MemoryStore::with(&[("ai_anthropic_api_key", "store-key-1")]);
        let env = MapEnv::with(&[("ANTHROPIC_API_KEY", "env-key-1")]);
        let c = resolve(&spec, &env, &store);
        assert_eq!(c.source, CredentialSource::Env("ANTHROPIC_API_KEY".into()));
        assert_eq!(c.key.unwrap().expose(), "env-key-1");
        let c = resolve(&spec, &MapEnv::new(), &store);
        assert_eq!(c.source, CredentialSource::Store("memory"));
        assert_eq!(c.key.unwrap().expose(), "store-key-1");
        let c = resolve(&spec, &MapEnv::new(), &MemoryStore::new());
        assert_eq!(c.source, CredentialSource::Missing);
        assert!(!c.source.is_usable());
        let ollama = builtin("ollama").unwrap();
        assert_eq!(
            resolve(&ollama, &MapEnv::new(), &MemoryStore::new()).source,
            CredentialSource::NotRequired
        );
        assert!(!format!("{env:?}").contains("env-key-1"));
        assert_eq!(CredentialSource::Store("keychain").label(), "Keychain");
    }
}
