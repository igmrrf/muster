//! Injectable URL opener for `o` (open link / join meeting, §8.1, §12.4).
//!
//! The pure [`Model`](crate::model::Model) never launches anything: it validates the URL and
//! emits [`EffectCmd::OpenUrl`](crate::model::EffectCmd::OpenUrl). The runtime hands that URL to
//! a [`UrlOpener`]. Tests inject [`RecordingOpener`] so no browser is ever launched, and the
//! `MUSTER_URL_OPENER` environment variable swaps the system launcher (`open` on macOS,
//! `xdg-open` elsewhere) for any command, e.g. a logging stub during manual verification.

use std::process::{Command, Stdio};
use std::sync::Mutex;

/// Environment variable naming a command that replaces the platform URL launcher.
pub const URL_OPENER_ENV: &str = "MUSTER_URL_OPENER";

/// Why a URL was refused before reaching any launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlOpenError {
    Empty,
    UnsupportedScheme(String),
    InvalidCharacters,
    MissingHost,
    Launch(String),
}

impl std::fmt::Display for UrlOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("URL is empty"),
            Self::UnsupportedScheme(s) => {
                write!(f, "only http(s) links can be opened (got `{s}`)")
            }
            Self::InvalidCharacters => f.write_str("URL contains whitespace or control characters"),
            Self::MissingHost => f.write_str("URL has no host"),
            Self::Launch(e) => write!(f, "failed to launch URL opener: {e}"),
        }
    }
}

impl std::error::Error for UrlOpenError {}

/// Validate a meeting / external link: trimmed, `http://` or `https://` only, a non-empty host,
/// and no whitespace or control characters (so it can never be parsed as launcher flags).
pub fn validate_open_url(raw: &str) -> Result<String, UrlOpenError> {
    let url = raw.trim();
    if url.is_empty() {
        return Err(UrlOpenError::Empty);
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(UrlOpenError::InvalidCharacters);
    }
    let lower = url.to_ascii_lowercase();
    let rest = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if let Some(rest) = lower.strip_prefix("http://") {
        rest
    } else {
        let scheme = url.split(':').next().unwrap_or(url).to_owned();
        return Err(UrlOpenError::UnsupportedScheme(scheme));
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or("");
    if host.is_empty() || host.starts_with(':') {
        return Err(UrlOpenError::MissingHost);
    }
    Ok(url.to_owned())
}

/// Extract the lowercase host (without port or userinfo) of a valid `http://` or `https://` URL.
#[must_use]
pub fn url_host(raw: &str) -> Option<String> {
    let url = validate_open_url(raw).ok()?;
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let host = hostport.split(':').next().unwrap_or("");
    (!host.is_empty()).then(|| host.to_owned())
}

/// True when `raw` is a valid HTTP(S) URL whose exact host is `meet.google.com`.
#[must_use]
pub fn is_google_meet_url(raw: &str) -> bool {
    url_host(raw).as_deref() == Some("meet.google.com")
}

/// Something that can open a validated URL.
pub trait UrlOpener {
    /// Open `url` (already validated by [`validate_open_url`]).
    fn open(&self, url: &str) -> Result<(), UrlOpenError>;
}

/// Platform launcher (`open` / `xdg-open`), overridable via [`URL_OPENER_ENV`].
#[derive(Debug, Clone, Default)]
pub struct SystemOpener {
    /// Explicit launcher command; `None` uses the env override or the platform default.
    pub launcher: Option<String>,
}

impl SystemOpener {
    /// Build from the environment (`MUSTER_URL_OPENER`), falling back to the platform default.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            launcher: std::env::var(URL_OPENER_ENV)
                .ok()
                .filter(|v| !v.trim().is_empty()),
        }
    }

    fn launcher(&self) -> String {
        if let Some(cmd) = &self.launcher {
            return cmd.clone();
        }
        if cfg!(target_os = "macos") {
            "open".to_owned()
        } else {
            "xdg-open".to_owned()
        }
    }
}

impl UrlOpener for SystemOpener {
    fn open(&self, url: &str) -> Result<(), UrlOpenError> {
        let url = validate_open_url(url)?;
        let launcher = self.launcher();
        // Detach the launcher from the TUI's terminal (its output would corrupt the screen)
        // and reap it on a background thread so it never lingers as a zombie.
        let mut child = Command::new(&launcher)
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| UrlOpenError::Launch(format!("`{launcher}`: {e}")))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

/// Test double that records opened URLs instead of launching anything.
#[derive(Debug, Default)]
pub struct RecordingOpener {
    pub opened: Mutex<Vec<String>>,
}

impl UrlOpener for RecordingOpener {
    fn open(&self, url: &str) -> Result<(), UrlOpenError> {
        let url = validate_open_url(url)?;
        if let Ok(mut v) = self.opened.lock() {
            v.push(url);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_http_and_https_only() {
        assert_eq!(
            validate_open_url(" https://meet.example.test/abc-defg ").unwrap(),
            "https://meet.example.test/abc-defg"
        );
        assert!(validate_open_url("http://zoom.example.test/j/1?pwd=x").is_ok());
        assert!(matches!(
            validate_open_url("file:///etc/passwd"),
            Err(UrlOpenError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            validate_open_url("javascript:alert(1)"),
            Err(UrlOpenError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            validate_open_url("-a Calculator"),
            Err(UrlOpenError::InvalidCharacters)
        ));
        assert!(matches!(
            validate_open_url("--help"),
            Err(UrlOpenError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            validate_open_url("https://"),
            Err(UrlOpenError::MissingHost)
        ));
        assert!(matches!(validate_open_url(""), Err(UrlOpenError::Empty)));
        assert!(matches!(
            validate_open_url("https://a.test/\nx"),
            Err(UrlOpenError::InvalidCharacters)
        ));
    }

    #[test]
    fn recording_opener_never_launches_and_rejects_bad_schemes() {
        let rec = RecordingOpener::default();
        rec.open("https://meet.example.test/x").unwrap();
        assert!(rec.open("ftp://example.test").is_err());
        assert_eq!(
            rec.opened.lock().unwrap().as_slice(),
            ["https://meet.example.test/x"]
        );
    }

    #[test]
    fn system_opener_uses_explicit_launcher_stub() {
        // `true` exits 0 without opening anything; proves the launcher is swappable.
        let opener = SystemOpener {
            launcher: Some("true".to_owned()),
        };
        opener.open("https://meet.example.test/x").unwrap();
        assert!(opener.open("mailto:x@example.test").is_err());
    }
}
