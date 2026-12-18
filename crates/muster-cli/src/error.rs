//! CLI error type with stable exit codes and a JSON rendering (SPEC §14).

use std::fmt;

use serde_json::{Value, json};

/// Exit-code class of a CLI failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Bad arguments, unknown entity, invalid query, unavailable feature: exit `1`.
    User,
    /// Unknown task id / missing record: exit `2`.
    NotFound,
    /// Sync or network failure: exit `3`.
    Sync,
    /// Unexpected I/O or database failure: exit `1`.
    Internal,
}

impl ErrorKind {
    /// Process exit code for this class.
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::User | Self::Internal => 1,
            Self::NotFound => 2,
            Self::Sync => 3,
        }
    }

    /// Stable machine-readable name used in JSON errors.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user_error",
            Self::NotFound => "not_found",
            Self::Sync => "sync_error",
            Self::Internal => "internal_error",
        }
    }
}

/// A CLI failure: message plus optional suggestion / hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub kind: ErrorKind,
    pub message: String,
    /// Closest-match suggestion or remediation hint.
    pub hint: Option<String>,
}

impl CliError {
    /// Exit-code-1 user error.
    pub fn user(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::User,
            message: message.into(),
            hint: None,
        }
    }

    /// Exit-code-2 not-found error.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::NotFound,
            message: message.into(),
            hint: None,
        }
    }

    /// Exit-code-3 sync / network error.
    pub fn sync(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Sync,
            message: message.into(),
            hint: None,
        }
    }

    /// Unexpected failure (exit `1`).
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Internal,
            message: message.into(),
            hint: None,
        }
    }

    /// Attach a hint / suggestion.
    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Process exit code.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        self.kind.exit_code()
    }

    /// JSON error object: `{"error": {"kind", "code", "message", "hint"}}`.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "error": {
                "kind": self.kind.as_str(),
                "code": self.exit_code(),
                "message": self.message,
                "hint": self.hint,
            }
        })
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error: {}", self.message)?;
        if let Some(hint) = &self.hint {
            write!(f, "\n  hint: {hint}")?;
        }
        Ok(())
    }
}

impl std::error::Error for CliError {}

impl From<muster_store::StoreError> for CliError {
    fn from(err: muster_store::StoreError) -> Self {
        match err {
            muster_store::StoreError::NotFound { entity, id } => {
                Self::not_found(format!("{entity} `{id}` not found"))
            }
            other => Self::internal(format!("database error: {other}")),
        }
    }
}

impl From<anyhow::Error> for CliError {
    fn from(err: anyhow::Error) -> Self {
        if let Some(store) = err.downcast_ref::<muster_store::StoreError>()
            && let muster_store::StoreError::NotFound { entity, id } = store
        {
            return Self::not_found(format!("{entity} `{id}` not found"));
        }
        Self::internal(format!("{err:#}"))
    }
}

impl From<std::io::Error> for CliError {
    fn from(err: std::io::Error) -> Self {
        Self::internal(format!("I/O error: {err}"))
    }
}

impl From<muster_daemon::ConfigLoadError> for CliError {
    fn from(err: muster_daemon::ConfigLoadError) -> Self {
        Self::user(format!("configuration error: {err}"))
            .with_hint("run `muster doctor` for details")
    }
}

/// Damerau-free Levenshtein distance (case-insensitive) for closest-match suggestions.
#[must_use]
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Closest candidate to `needle` (prefix/substring matches first, then edit distance ≤ 3).
#[must_use]
pub fn closest_match<'a>(
    needle: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let lower = needle.to_lowercase();
    let mut best: Option<(usize, &str)> = None;
    for cand in candidates {
        let cl = cand.to_lowercase();
        let score = if cl.starts_with(&lower) || lower.starts_with(&cl) {
            0
        } else if cl.contains(&lower) || lower.contains(&cl) {
            1
        } else {
            let d = edit_distance(&lower, &cl);
            if d > 3 || d >= cl.len().max(1) {
                continue;
            }
            d + 1
        };
        if best.is_none_or(|(s, _)| score < s) {
            best = Some((score, cand));
        }
    }
    best.map(|(_, c)| c.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_and_json_shape() {
        let e = CliError::not_found("task `#9` not found").with_hint("run `muster ls`");
        assert_eq!(e.exit_code(), 2);
        let j = e.to_json();
        assert_eq!(j["error"]["kind"], "not_found");
        assert_eq!(j["error"]["code"], 2);
        assert_eq!(CliError::user("x").exit_code(), 1);
    }

    #[test]
    fn closest_match_prefers_prefix_then_distance() {
        let c = ["payments", "platform", "personal"];
        assert_eq!(closest_match("paymnts", c).as_deref(), Some("payments"));
        assert_eq!(closest_match("plat", c).as_deref(), Some("platform"));
        assert_eq!(closest_match("zzzzzz", c), None);
    }
}
