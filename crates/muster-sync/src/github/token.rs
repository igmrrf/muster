//! `muster auth github [account]` (SPEC §9.1, §14): reuse `gh auth token` for the default
//! account when the GitHub CLI is signed in, otherwise a personal access token read without
//! echo. The token is verified (`GET /user`) and stored only through the [`SecretStore`]
//! (`github_<account>_token`); it is never printed, logged or written to config / SQLite.
//!
//! The `gh` invocation sits behind [`TokenSource`] so tests use a fake and runtime checks use
//! a sandbox `PATH` shim; nothing here ever runs a real `gh` in tests.

use std::process::{Command, Stdio};

use muster_core::SecretString;

use super::api::{Api, gh_host};
use crate::provider::ProviderError;
use crate::secrets::{SecretStore, token_key};

/// Account id used when `muster auth github` names none and none is configured.
pub const DEFAULT_ACCOUNT: &str = "default";

/// Somewhere a ready-made token may come from (the GitHub CLI).
pub trait TokenSource: Send + Sync {
    /// Short name shown to the user (`gh`).
    fn name(&self) -> &str;
    /// A token for `host`, or `None` when unavailable (not installed, not signed in).
    fn token(&self, host: &str) -> Option<SecretString>;
}

/// `gh auth token --hostname <host>` (stdout only; stderr discarded).
///
/// Development builds (`dev-fixtures`: tests and runtime checks) never run a `gh` found on the
/// user's `PATH` by accident: they only call the program named by `MUSTER_GH` (a sandbox shim)
/// and otherwise behave as if `gh` were not installed.
#[derive(Debug, Clone)]
pub struct GhCli {
    program: Option<std::ffi::OsString>,
}

impl Default for GhCli {
    fn default() -> Self {
        #[cfg(feature = "dev-fixtures")]
        let program = std::env::var_os("MUSTER_GH").filter(|p| !p.is_empty());
        #[cfg(not(feature = "dev-fixtures"))]
        let program = Some("gh".into());
        Self { program }
    }
}

impl GhCli {
    /// Run an explicit program instead of `gh`.
    #[must_use]
    pub fn with_program(program: impl Into<std::ffi::OsString>) -> Self {
        Self {
            program: Some(program.into()),
        }
    }
}

impl TokenSource for GhCli {
    fn name(&self) -> &str {
        "gh"
    }

    fn token(&self, host: &str) -> Option<SecretString> {
        let out = Command::new(self.program.as_ref()?)
            .args(["auth", "token", "--hostname", host])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let token = String::from_utf8(out.stdout).ok()?;
        let token = token.trim();
        (!token.is_empty()).then(|| SecretString::new(token))
    }
}

/// Where the stored token came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Reused from the GitHub CLI.
    GhCli,
    /// Entered personal access token.
    Pat,
}

impl Origin {
    /// Stable identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GhCli => "gh",
            Self::Pat => "pat",
        }
    }
}

/// Successful sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIn {
    pub account_id: String,
    pub login: String,
    pub origin: Origin,
    /// Secret-store key the token was saved under.
    pub key: String,
    pub api_base: String,
}

/// Sign-in failure (never contains the token).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignInError {
    #[error("no token entered")]
    NoToken,
    #[error("GitHub rejected the token: {0}")]
    Rejected(String),
    #[error("could not reach GitHub: {0}")]
    Unreachable(String),
    #[error("could not read the token: {0}")]
    Input(String),
    #[error("could not store the token: {0}")]
    Store(String),
}

/// Verify `token` against `GET {base}/user`; returns the login.
pub async fn verify(base: Option<&str>, token: &SecretString) -> Result<String, ProviderError> {
    let api = Api::new(base, None, Some(token.clone()));
    let user: serde_json::Value = api.get_json("/user").await?;
    user["login"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ProviderError::InvalidResponse("`/user` has no login".to_owned()))
}

/// Blocking [`verify`] on a private current-thread runtime (the CLI has no async runtime).
pub fn verify_blocking(base: Option<&str>, token: &SecretString) -> Result<String, ProviderError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| ProviderError::Network(e.to_string()))?;
    rt.block_on(verify(base, token))
}

fn classify(e: ProviderError) -> SignInError {
    match e {
        ProviderError::Http {
            status, message, ..
        } if (400..500).contains(&status) => {
            SignInError::Rejected(format!("HTTP {status}: {message}"))
        }
        other => SignInError::Unreachable(other.to_string()),
    }
}

/// Sign `account_id` in: try `source` (only for the [`DEFAULT_ACCOUNT`]), else read a PAT with
/// `read_pat`; verify it, then store it under `github_<account>_token`.
pub fn sign_in(
    account_id: &str,
    base: Option<&str>,
    source: Option<&dyn TokenSource>,
    read_pat: &mut dyn FnMut() -> std::io::Result<Option<String>>,
    secrets: &dyn SecretStore,
) -> Result<SignedIn, SignInError> {
    let api_base = base
        .unwrap_or(super::api::DEFAULT_API_BASE)
        .trim_end_matches('/')
        .to_owned();
    let mut candidate = None;
    if account_id == DEFAULT_ACCOUNT
        && let Some(src) = source
        && let Some(token) = src.token(&gh_host(&api_base))
    {
        match verify_blocking(Some(&api_base), &token) {
            Ok(login) => candidate = Some((token, login, Origin::GhCli)),
            Err(e @ ProviderError::Http { .. }) => {
                tracing::info!(error = %e, "github: `gh` token rejected; asking for a PAT");
            }
            Err(e) => return Err(classify(e)),
        }
    }
    let (token, login, origin) = match candidate {
        Some(c) => c,
        None => {
            let raw = read_pat()
                .map_err(|e| SignInError::Input(e.to_string()))?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or(SignInError::NoToken)?;
            let token = SecretString::new(raw);
            let login = verify_blocking(Some(&api_base), &token).map_err(classify)?;
            (token, login, Origin::Pat)
        }
    };
    let key = token_key(super::PROVIDER, account_id);
    secrets
        .set(&key, &token)
        .map_err(|e| SignInError::Store(e.to_string()))?;
    Ok(SignedIn {
        account_id: account_id.to_owned(),
        login,
        origin,
        key,
        api_base,
    })
}
