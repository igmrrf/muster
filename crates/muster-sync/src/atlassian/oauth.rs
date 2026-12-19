//! Atlassian OAuth 2.0 (3LO) with a bring-your-own Developer Console app (SPEC §9.3).
//!
//! - The app's `client_id` / `client_secret` live in the secret store under
//!   `atlassian_<account>_oauth` (Atlassian requires the secret for the code exchange; PKCE is
//!   not available, ECO-283).
//! - The sign-in listens on the app's fixed loopback callback (`http://127.0.0.1:8742/callback`
//!   by default) and reuses the Google flow's loopback listener (per-connection read timeout)
//!   and [`BrowserOpener`] trait, so tests and runtime checks drive it with the fake opener.
//! - Refresh tokens rotate: every refresh returns a new one and disables the old. A refresh
//!   therefore runs while holding an exclusive `flock(2)` on `atlassian-<account>.lock` in the
//!   state directory, re-reads the stored token under the lock (another process may have just
//!   rotated it) and writes the new one before releasing the lock, so concurrent refreshes never
//!   lose a token.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use muster_core::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::google::oauth::{
    AuthError, BrowserOpener, CONN_READ_TIMEOUT, random_b64, wait_for_code,
};
use crate::provider::scrub;

/// Production authorization endpoint.
pub const AUTH_URL: &str = "https://auth.atlassian.com/authorize";
/// Production token endpoint.
pub const TOKEN_URL: &str = "https://auth.atlassian.com/oauth/token";
/// Production API gateway (`/ex/jira/{cloudId}`, `/oauth/token/accessible-resources`).
pub const API_BASE: &str = "https://api.atlassian.com";

/// Scopes requested by the 3LO sign-in (classic Jira scopes plus the Agile sprint scopes).
pub const SCOPES: [&str; 6] = [
    "read:jira-work",
    "write:jira-work",
    "read:jira-user",
    "read:sprint:jira-software",
    "read:issue:jira-software",
    "offline_access",
];

/// An access token is refreshed when it expires within this leeway (SPEC: 10 minutes).
pub const REFRESH_LEEWAY: Duration = Duration::from_secs(600);

/// Secret-store key of an account's BYO OAuth client (`atlassian_<id>_oauth`).
#[must_use]
pub fn client_key(account_id: &str) -> String {
    format!("{}_{account_id}_oauth", super::PROVIDER)
}

/// The user's Developer Console app (`atlassian_<id>_oauth`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthClient {
    pub client_id: String,
    pub client_secret: String,
}

impl std::fmt::Debug for OAuthClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthClient")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

impl OAuthClient {
    /// Parse the stored blob.
    pub fn from_secret(s: &SecretString) -> Result<Self, String> {
        serde_json::from_str(s.expose()).map_err(|_| {
            "stored Atlassian OAuth client is not a Muster record; run `muster auth atlassian`"
                .to_owned()
        })
    }

    /// Serialize for the secret store.
    #[must_use]
    pub fn to_secret(&self) -> SecretString {
        SecretString::new(serde_json::to_string(self).unwrap_or_default())
    }
}

/// The rotating 3LO token pair stored under `atlassian_<id>_token`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthToken {
    pub refresh_token: String,
    #[serde(default)]
    pub access_token: Option<String>,
    /// Access-token expiry (epoch seconds).
    #[serde(default)]
    pub expires_at: Option<i64>,
}

impl std::fmt::Debug for OAuthToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthToken")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl OAuthToken {
    /// Parse the stored blob.
    pub fn from_secret(s: &SecretString) -> Result<Self, String> {
        serde_json::from_str(s.expose()).map_err(|_| {
            "stored Atlassian credential is not an OAuth token record; run `muster auth atlassian`"
                .to_owned()
        })
    }

    /// Serialize for the secret store.
    #[must_use]
    pub fn to_secret(&self) -> SecretString {
        SecretString::new(serde_json::to_string(self).unwrap_or_default())
    }

    /// The access token when it stays valid beyond [`REFRESH_LEEWAY`].
    #[must_use]
    pub fn fresh_access(&self, now: Timestamp) -> Option<(SecretString, i64)> {
        let leeway = i64::try_from(REFRESH_LEEWAY.as_secs()).unwrap_or(600);
        match (&self.access_token, self.expires_at) {
            (Some(t), Some(exp)) if exp > now.as_second() + leeway => {
                Some((SecretString::new(t.clone()), exp))
            }
            _ => None,
        }
    }
}

/// Token endpoint response.
#[derive(Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub expires_in: Option<i64>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse")
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl TokenResponse {
    /// The stored record after this response (`previous` refresh token kept when the server
    /// did not rotate it).
    #[must_use]
    pub fn into_token(self, previous: Option<&str>, now: Timestamp) -> Option<OAuthToken> {
        let refresh = self.refresh_token.or_else(|| previous.map(str::to_owned))?;
        let exp = now
            .checked_add(SignedDuration::from_secs(self.expires_in.unwrap_or(3600)))
            .unwrap_or(now)
            .as_second();
        Some(OAuthToken {
            refresh_token: refresh,
            access_token: Some(self.access_token),
            expires_at: Some(exp),
        })
    }
}

/// POST a JSON body to the token endpoint; errors are `(status, scrubbed message)` with
/// `0` for transport failures.
pub async fn token_request(
    http: &reqwest::Client,
    token_url: &str,
    body: &Value,
    secrets: &[&str],
) -> Result<TokenResponse, (u16, String)> {
    let resp = http
        .post(token_url)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| (0, format!("network error: {}", e.without_url())))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    let mut scrubbed = text.clone();
    for s in secrets {
        if !s.is_empty() {
            scrubbed = scrubbed.replace(s, muster_core::secret::REDACTED);
        }
    }
    let scrubbed = scrub(&scrubbed, None);
    if !(200..300).contains(&status) {
        return Err((status, scrubbed));
    }
    serde_json::from_str(&text).map_err(|_| (status, "token response is not JSON".to_owned()))
}

/// Exchange a refresh token (`grant_type=refresh_token`).
pub async fn refresh_request(
    http: &reqwest::Client,
    token_url: &str,
    client: &OAuthClient,
    refresh_token: &str,
) -> Result<TokenResponse, (u16, String)> {
    token_request(
        http,
        token_url,
        &json!({
            "grant_type": "refresh_token",
            "client_id": client.client_id,
            "client_secret": client.client_secret,
            "refresh_token": refresh_token,
        }),
        &[refresh_token, client.client_secret.as_str()],
    )
    .await
}

/// An exclusive `flock(2)` held until dropped (the kernel also releases it on exit / crash).
#[derive(Debug)]
pub struct RefreshLock {
    _file: File,
}

impl RefreshLock {
    /// Block until the exclusive lock on `path` is held (creates the file and its directory).
    pub fn acquire(path: &Path) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.lock()?;
        Ok(Self { _file: file })
    }
}

/// Default refresh-lock path: `$XDG_STATE_HOME/muster/atlassian-<account>.lock`.
#[must_use]
pub fn default_lock_path(account_id: &str) -> PathBuf {
    let var = |k: &str| std::env::var(k).ok();
    let state = muster_core::MusterPaths::from_env_vars(
        var("XDG_CONFIG_HOME").as_deref(),
        var("XDG_DATA_HOME").as_deref(),
        var("XDG_STATE_HOME").as_deref(),
        var("HOME").as_deref(),
    )
    .map_or_else(|_| std::env::temp_dir().join("muster"), |p| p.state_dir);
    state.join(format!("{}-{account_id}.lock", super::PROVIDER))
}

/// Endpoints of the 3LO sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthEndpoints {
    pub auth_url: String,
    pub token_url: String,
}

/// Result of a completed 3LO sign-in.
#[derive(Debug)]
pub struct Authorized {
    pub token: OAuthToken,
    pub redirect_uri: String,
}

fn listen_addr(callback_url: &str) -> Result<(String, String), AuthError> {
    let url = url::Url::parse(callback_url)
        .map_err(|e| AuthError::Listener(format!("bad callback URL: {e}")))?;
    let host = url.host_str().unwrap_or("127.0.0.1");
    let host = if host == "localhost" {
        "127.0.0.1"
    } else {
        host
    };
    let port = url
        .port()
        .ok_or_else(|| AuthError::Listener("the callback URL needs an explicit port".into()))?;
    Ok((format!("{host}:{port}"), callback_url.to_owned()))
}

/// Run the 3LO authorization-code flow on the app's fixed loopback `callback_url`.
pub async fn authorize(
    endpoints: &AuthEndpoints,
    client: &OAuthClient,
    callback_url: &str,
    opener: &dyn BrowserOpener,
    timeout: Duration,
) -> Result<Authorized, AuthError> {
    let (addr, redirect_uri) = listen_addr(callback_url)?;
    let listener = TcpListener::bind(&addr).await.map_err(|e| {
        AuthError::Listener(format!(
            "{addr}: {e} (the callback port must match the app's Callback URL)"
        ))
    })?;
    let state = random_b64(24);
    let mut url = url::Url::parse(&endpoints.auth_url)
        .map_err(|e| AuthError::Browser(format!("bad authorization URL: {e}")))?;
    url.query_pairs_mut()
        .append_pair("audience", "api.atlassian.com")
        .append_pair("client_id", &client.client_id)
        .append_pair("scope", &SCOPES.join(" "))
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("state", &state)
        .append_pair("response_type", "code")
        .append_pair("prompt", "consent");
    opener.open(url.as_str()).map_err(AuthError::Browser)?;
    let code = tokio::time::timeout(timeout, wait_for_code(&listener, &state, CONN_READ_TIMEOUT))
        .await
        .map_err(|_| AuthError::Timeout)??;
    drop(listener);
    let http = super::client::http_client().map_err(AuthError::Network)?;
    let tok = token_request(
        &http,
        &endpoints.token_url,
        &json!({
            "grant_type": "authorization_code",
            "client_id": client.client_id,
            "client_secret": client.client_secret,
            "code": code,
            "redirect_uri": redirect_uri,
        }),
        &[code.as_str(), client.client_secret.as_str()],
    )
    .await
    .map_err(|(status, msg)| {
        if status == 0 {
            AuthError::Network(msg)
        } else {
            AuthError::Token(format!("HTTP {status}: {msg}"))
        }
    })?;
    let token = tok.into_token(None, Timestamp::now()).ok_or_else(|| {
        AuthError::Token(
            "Atlassian returned no refresh token; add the `offline_access` scope to the app"
                .to_owned(),
        )
    })?;
    Ok(Authorized {
        token,
        redirect_uri,
    })
}

/// [`authorize`] on a private current-thread runtime (the CLI).
pub fn authorize_blocking(
    endpoints: &AuthEndpoints,
    client: &OAuthClient,
    callback_url: &str,
    opener: &dyn BrowserOpener,
    timeout: Duration,
) -> Result<Authorized, AuthError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| AuthError::Listener(e.to_string()))?;
    rt.block_on(authorize(endpoints, client, callback_url, opener, timeout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_without_leaking() {
        let c = OAuthClient {
            client_id: "app-id".into(),
            client_secret: "cs-secret".into(),
        };
        assert_eq!(OAuthClient::from_secret(&c.to_secret()).unwrap(), c);
        assert!(!format!("{c:?}").contains("cs-secret"));
        let t = OAuthToken {
            refresh_token: "rt-secret".into(),
            access_token: Some("at-secret".into()),
            expires_at: Some(2_000_000_000),
        };
        assert_eq!(OAuthToken::from_secret(&t.to_secret()).unwrap(), t);
        let dbg = format!("{t:?}");
        assert!(!dbg.contains("rt-secret") && !dbg.contains("at-secret"));
        assert!(OAuthToken::from_secret(&SecretString::new("plain-api-token")).is_err());
    }

    #[test]
    fn fresh_access_honours_the_ten_minute_leeway() {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let mk = |exp: i64| OAuthToken {
            refresh_token: "r".into(),
            access_token: Some("a".into()),
            expires_at: Some(exp),
        };
        assert!(mk(1_800_000_000 + 601).fresh_access(now).is_some());
        assert!(mk(1_800_000_000 + 600).fresh_access(now).is_none());
        assert!(mk(1_800_000_000 - 1).fresh_access(now).is_none());
    }

    #[test]
    fn callback_needs_a_fixed_port() {
        assert_eq!(
            listen_addr("http://127.0.0.1:8742/callback").unwrap().0,
            "127.0.0.1:8742"
        );
        assert_eq!(
            listen_addr("http://localhost:9000/cb").unwrap().0,
            "127.0.0.1:9000"
        );
        assert!(listen_addr("http://127.0.0.1/callback").is_err());
    }
}
