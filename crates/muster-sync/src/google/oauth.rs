//! Google OAuth 2.0 for installed apps: bring-your-own Desktop client JSON, PKCE (S256) and a
//! loopback redirect on `http://127.0.0.1:{random}` (SPEC §8.2, research
//! `google-calendar-oauth.md`).
//!
//! Hand-rolled over `reqwest` 0.13 instead of the `oauth2` crate (whose HTTP feature pins
//! reqwest 0.12 and pulls `chrono`). The "open the browser" step is the [`BrowserOpener`] trait:
//! release builds run macOS `open`, tests and runtime checks use a fake that performs the
//! redirect against the loopback listener itself.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use muster_core::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::provider::scrub;

/// Calendar scopes Muster requests (research: `calendar.events` cannot create the `Muster`
/// calendar, so `calendar.app.created` is needed too).
pub const SCOPES: [&str; 3] = [
    "https://www.googleapis.com/auth/calendar.events",
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
    "https://www.googleapis.com/auth/calendar.app.created",
];

/// Production authorization endpoint.
pub const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
/// Production token endpoint.
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Production Calendar API base.
pub const API_BASE: &str = "https://www.googleapis.com/calendar/v3";

/// OAuth / API endpoints (injectable for wiremock and local fixture servers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub auth_url: String,
    pub token_url: String,
    pub api_base: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            auth_url: AUTH_URL.to_owned(),
            token_url: TOKEN_URL.to_owned(),
            api_base: API_BASE.to_owned(),
        }
    }
}

/// OAuth failures (never carry token values).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AuthError {
    #[error("invalid client JSON: {0}")]
    ClientJson(String),
    #[error("could not start the loopback listener: {0}")]
    Listener(String),
    #[error("could not open the browser: {0}")]
    Browser(String),
    #[error("timed out waiting for the browser redirect")]
    Timeout,
    #[error("authorization denied: {0}")]
    Denied(String),
    #[error("state mismatch in the OAuth redirect (possible CSRF); try again")]
    StateMismatch,
    #[error("token request failed: {0}")]
    Token(String),
    #[error("network error: {0}")]
    Network(String),
}

/// The user's Desktop OAuth client (`client_secret_*.json`, `installed` section).
#[derive(Clone, PartialEq, Eq)]
pub struct ClientSecrets {
    pub client_id: String,
    /// Desktop clients are public; Google still issues a secret that the token calls accept.
    pub client_secret: Option<SecretString>,
}

impl std::fmt::Debug for ClientSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientSecrets")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Parse a downloaded client JSON (`{"installed": {...}}`; `web` is accepted too).
pub fn parse_client_json(raw: &str) -> Result<ClientSecrets, AuthError> {
    let v: Value =
        serde_json::from_str(raw).map_err(|e| AuthError::ClientJson(format!("not JSON ({e})")))?;
    let section = v.get("installed").or_else(|| v.get("web")).ok_or_else(|| {
        AuthError::ClientJson(
            "expected an `installed` section (create a Desktop app client)".to_owned(),
        )
    })?;
    let client_id = section["client_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| AuthError::ClientJson("missing `client_id`".to_owned()))?
        .to_owned();
    let client_secret = section["client_secret"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(SecretString::new);
    Ok(ClientSecrets {
        client_id,
        client_secret,
    })
}

/// What `muster auth google` stores in the secret store under `google_<account>_token`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleCredential {
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    pub refresh_token: String,
    #[serde(default)]
    pub access_token: Option<String>,
    /// Access-token expiry (epoch seconds).
    #[serde(default)]
    pub expires_at: Option<i64>,
}

impl std::fmt::Debug for GoogleCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleCredential")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

impl GoogleCredential {
    /// Parse the stored blob.
    pub fn from_secret(s: &SecretString) -> Result<Self, String> {
        serde_json::from_str(s.expose()).map_err(|_| {
            "stored Google credential is not a Muster OAuth record; run `muster auth google`"
                .to_owned()
        })
    }

    /// Serialize for the secret store.
    #[must_use]
    pub fn to_secret(&self) -> SecretString {
        SecretString::new(serde_json::to_string(self).unwrap_or_default())
    }

    /// The client this credential was issued to.
    #[must_use]
    pub fn client(&self) -> ClientSecrets {
        ClientSecrets {
            client_id: self.client_id.clone(),
            client_secret: self.client_secret.clone().map(SecretString::new),
        }
    }
}

/// A PKCE verifier and its S256 challenge.
#[derive(Clone)]
pub struct Pkce {
    pub verifier: SecretString,
    pub challenge: String,
}

pub(crate) fn random_b64(bytes: usize) -> String {
    let mut buf = vec![0_u8; bytes];
    // getrandom only fails when the OS RNG is unavailable; fall back to time-derived bytes so the
    // flow still works (the state check and PKCE then only lose entropy, never correctness).
    if getrandom::fill(&mut buf).is_err() {
        let seed = Timestamp::now().as_nanosecond().to_le_bytes();
        for (i, b) in buf.iter_mut().enumerate() {
            *b = seed[i % seed.len()] ^ u8::try_from(i % 251).unwrap_or(0);
        }
    }
    URL_SAFE_NO_PAD.encode(buf)
}

/// S256 challenge of `verifier` (RFC 7636 §4.2).
#[must_use]
pub fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

impl Pkce {
    /// Fresh verifier (64 random bytes -> 86 URL-safe characters) and challenge.
    #[must_use]
    pub fn generate() -> Self {
        let verifier = random_b64(64);
        let challenge = s256(&verifier);
        Self {
            verifier: SecretString::new(verifier),
            challenge,
        }
    }
}

/// Opens the consent URL (the system browser in release builds).
pub trait BrowserOpener: Send + Sync {
    /// Open `url`; must return promptly (the redirect arrives on the loopback listener).
    fn open(&self, url: &str) -> Result<(), String>;
}

/// macOS `open <url>`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemOpener;

impl BrowserOpener for SystemOpener {
    fn open(&self, url: &str) -> Result<(), String> {
        std::process::Command::new("/usr/bin/open")
            .arg(url)
            .status()
            .map_err(|e| e.to_string())
            .and_then(|s| {
                if s.success() {
                    Ok(())
                } else {
                    Err(format!("`open` exited with {s}"))
                }
            })
    }
}

/// Prints the URL to stderr for the user to open (development builds without an opener).
#[derive(Debug, Default, Clone, Copy)]
pub struct PrintOpener;

impl BrowserOpener for PrintOpener {
    fn open(&self, url: &str) -> Result<(), String> {
        eprintln!("Open this URL to authorize Muster:\n  {url}");
        Ok(())
    }
}

/// Fake browser for tests and runtime checks: GETs the consent URL on a background thread and
/// follows the authorization server's redirect to the loopback listener, like a browser would.
#[cfg(any(test, feature = "dev-fixtures"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct FetchOpener;

#[cfg(any(test, feature = "dev-fixtures"))]
impl BrowserOpener for FetchOpener {
    fn open(&self, url: &str) -> Result<(), String> {
        let url = url.to_owned();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::limited(5))
                    .build();
                if let Ok(c) = client {
                    let _ = c.get(&url).send().await;
                }
            });
        });
        Ok(())
    }
}

/// Environment variable choosing the browser opener in `dev-fixtures` builds: `fetch` (the
/// fake browser), `system` (macOS `open`) or `print` (default: print the URL only). Release
/// builds ignore it and always use the system browser.
pub const OPENER_ENV: &str = "MUSTER_BROWSER_OPENER";

/// The browser opener for `muster auth google`.
#[must_use]
pub fn default_opener() -> Box<dyn BrowserOpener> {
    #[cfg(feature = "dev-fixtures")]
    {
        return match std::env::var(OPENER_ENV).ok().as_deref() {
            Some("fetch") => Box::new(FetchOpener),
            Some("system") => Box::new(SystemOpener),
            _ => Box::new(PrintOpener),
        };
    }
    #[allow(unreachable_code)]
    Box::new(SystemOpener)
}

/// Token endpoint response.
#[derive(Clone, PartialEq, Eq, Deserialize)]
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
    /// Absolute expiry of the access token.
    #[must_use]
    pub fn expires_at(&self, now: Timestamp) -> Option<i64> {
        self.expires_in.map(|s| {
            now.checked_add(SignedDuration::from_secs(s))
                .unwrap_or(now)
                .as_second()
        })
    }
}

/// Shared HTTP client for OAuth / API calls.
pub fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("muster/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

/// POST a form to the token endpoint.
pub async fn token_request(
    http: &reqwest::Client,
    token_url: &str,
    pairs: &[(&str, &str)],
    secrets: &[&str],
) -> Result<TokenResponse, (u16, String)> {
    let resp = http
        .post(token_url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(pairs))
        .send()
        .await
        .map_err(|e| (0, format!("network error: {e}")))?;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    let mut scrubbed = body.clone();
    for s in secrets {
        if !s.is_empty() {
            scrubbed = scrubbed.replace(s, muster_core::secret::REDACTED);
        }
    }
    let scrubbed = scrub(&scrubbed, None);
    if !(200..300).contains(&status) {
        return Err((status, scrubbed));
    }
    serde_json::from_str(&body).map_err(|_| (status, "token response is not JSON".to_owned()))
}

/// Exchange a refresh token for a new access token.
pub async fn refresh(
    http: &reqwest::Client,
    token_url: &str,
    cred: &GoogleCredential,
) -> Result<TokenResponse, (u16, String)> {
    let secret = cred.client_secret.clone().unwrap_or_default();
    let mut pairs = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", cred.refresh_token.as_str()),
        ("client_id", cred.client_id.as_str()),
    ];
    if !secret.is_empty() {
        pairs.push(("client_secret", secret.as_str()));
    }
    token_request(
        http,
        token_url,
        &pairs,
        &[&cred.refresh_token, secret.as_str()],
    )
    .await
}

/// Result of a completed browser authorization.
#[derive(Debug)]
pub struct Authorized {
    pub credential: GoogleCredential,
    pub redirect_uri: String,
}

fn parse_query(target: &str) -> Vec<(String, String)> {
    let q = target.split_once('?').map_or("", |(_, q)| q);
    url::form_urlencoded::parse(q.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

const DONE_PAGE: &str = "<!doctype html><title>Muster</title><p>Muster is authorized. You can close this tab and return to the terminal.</p>";

/// Run the installed-app flow: loopback listener on a random port, consent URL with PKCE S256
/// and a random `state`, browser via `opener`, then the code exchange.
pub async fn authorize(
    endpoints: &Endpoints,
    client: &ClientSecrets,
    opener: &dyn BrowserOpener,
    timeout: Duration,
    login_hint: Option<&str>,
) -> Result<Authorized, AuthError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| AuthError::Listener(e.to_string()))?;
    let port = listener
        .local_addr()
        .map_err(|e| AuthError::Listener(e.to_string()))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}");
    let pkce = Pkce::generate();
    let state = random_b64(24);
    let mut url = url::Url::parse(&endpoints.auth_url)
        .map_err(|e| AuthError::Browser(format!("bad authorization URL: {e}")))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &client.client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", &SCOPES.join(" "))
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent");
        if let Some(h) = login_hint {
            q.append_pair("login_hint", h);
        }
    }
    opener.open(url.as_str()).map_err(AuthError::Browser)?;

    let code = tokio::time::timeout(timeout, wait_for_code(&listener, &state, CONN_READ_TIMEOUT))
        .await
        .map_err(|_| AuthError::Timeout)??;

    let http = http_client().map_err(AuthError::Network)?;
    let secret = client
        .client_secret
        .as_ref()
        .map(|s| s.expose().to_owned())
        .unwrap_or_default();
    let mut pairs = vec![
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("client_id", client.client_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("code_verifier", pkce.verifier.expose()),
    ];
    if !secret.is_empty() {
        pairs.push(("client_secret", secret.as_str()));
    }
    let tok = token_request(
        &http,
        &endpoints.token_url,
        &pairs,
        &[code.as_str(), secret.as_str(), pkce.verifier.expose()],
    )
    .await
    .map_err(|(status, msg)| {
        if status == 0 {
            AuthError::Network(msg)
        } else {
            AuthError::Token(format!("HTTP {status}: {msg}"))
        }
    })?;
    let refresh_token = tok.refresh_token.clone().ok_or_else(|| {
        AuthError::Token(
            "Google returned no refresh token; remove Muster's access in your Google Account and retry"
                .to_owned(),
        )
    })?;
    let now = Timestamp::now();
    Ok(Authorized {
        credential: GoogleCredential {
            client_id: client.client_id.clone(),
            client_secret: client.client_secret.as_ref().map(|s| s.expose().to_owned()),
            refresh_token,
            access_token: Some(tok.access_token.clone()),
            expires_at: tok.expires_at(now),
        },
        redirect_uri,
    })
}

/// [`authorize`] on a private current-thread runtime (synchronous callers such as the CLI).
pub fn authorize_blocking(
    endpoints: &Endpoints,
    client: &ClientSecrets,
    opener: &dyn BrowserOpener,
    timeout: Duration,
    login_hint: Option<&str>,
) -> Result<Authorized, AuthError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| AuthError::Listener(e.to_string()))?;
    rt.block_on(authorize(endpoints, client, opener, timeout, login_hint))
}

async fn respond(stream: &mut tokio::net::TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// How long one loopback connection may stay silent before it is dropped (a browser preconnect
/// socket must not stall the real redirect behind it).
pub(crate) const CONN_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Accept loopback connections until one carries the OAuth redirect.
pub(crate) async fn wait_for_code(
    listener: &TcpListener,
    state: &str,
    read_timeout: Duration,
) -> Result<String, AuthError> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|e| AuthError::Listener(e.to_string()))?;
        let mut buf = vec![0_u8; 8192];
        let Ok(read) = tokio::time::timeout(read_timeout, stream.read(&mut buf)).await else {
            // Idle connection: drop it and keep listening.
            continue;
        };
        let n = read.unwrap_or(0);
        let head = String::from_utf8_lossy(&buf[..n]).to_string();
        let target = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/")
            .to_owned();
        let params = parse_query(&target);
        let get = |k: &str| {
            params
                .iter()
                .find(|(pk, _)| pk == k)
                .map(|(_, v)| v.clone())
        };
        if get("code").is_none() && get("error").is_none() {
            // favicon and other stray requests
            respond(&mut stream, "404 Not Found", "").await;
            continue;
        }
        if get("state").as_deref() != Some(state) {
            respond(&mut stream, "400 Bad Request", "State mismatch.").await;
            return Err(AuthError::StateMismatch);
        }
        if let Some(e) = get("error") {
            respond(&mut stream, "200 OK", "Authorization was denied.").await;
            return Err(AuthError::Denied(e));
        }
        respond(&mut stream, "200 OK", DONE_PAGE).await;
        return get("code").ok_or(AuthError::Denied("no code".to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn idle_loopback_connection_does_not_stall_the_redirect() {
        // R1-5: an idle (preconnect) socket is dropped after the per-connection read timeout.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let waiter = tokio::spawn(async move {
            wait_for_code(&listener, "st", Duration::from_millis(200)).await
        });
        let _idle = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut real = tokio::net::TcpStream::connect(addr).await.unwrap();
        real.write_all(b"GET /?code=abc&state=st HTTP/1.1\r\nhost: x\r\n\r\n")
            .await
            .unwrap();
        let code = tokio::time::timeout(Duration::from_secs(3), waiter)
            .await
            .expect("redirect stalled behind the idle connection")
            .unwrap()
            .unwrap();
        assert_eq!(code, "abc");
    }

    #[test]
    fn s256_matches_rfc7636_example() {
        // RFC 7636 Appendix B.
        assert_eq!(
            s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let p = Pkce::generate();
        assert!((43..=128).contains(&p.verifier.expose().len()));
        assert_eq!(p.challenge, s256(p.verifier.expose()));
        assert_ne!(Pkce::generate().verifier, p.verifier);
    }

    #[test]
    fn client_json_parses_and_redacts() {
        let c = parse_client_json(
            r#"{"installed":{"client_id":"example-id.apps.example","client_secret":"shh","redirect_uris":["http://localhost"]}}"#,
        )
        .unwrap();
        assert_eq!(c.client_id, "example-id.apps.example");
        assert!(!format!("{c:?}").contains("shh"));
        assert!(parse_client_json("{}").is_err());
        assert!(parse_client_json("nope").is_err());
        assert!(parse_client_json(r#"{"installed":{"client_secret":"x"}}"#).is_err());
    }

    #[test]
    fn credential_round_trips_without_leaking_in_debug() {
        let c = GoogleCredential {
            client_id: "id".into(),
            client_secret: Some("cs".into()),
            refresh_token: "rt-secret".into(),
            access_token: Some("at-secret".into()),
            expires_at: Some(5),
        };
        let back = GoogleCredential::from_secret(&c.to_secret()).unwrap();
        assert_eq!(back, c);
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("rt-secret") && !dbg.contains("at-secret"));
        assert!(GoogleCredential::from_secret(&SecretString::new("plain")).is_err());
    }
}
