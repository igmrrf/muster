//! Secret wrapper that redacts values in `Debug` and `Display`.

use std::fmt;

/// Sentinel string emitted whenever a [`SecretString`] is formatted.
pub const REDACTED: &str = "[REDACTED]";

/// A sensitive string (API key, OAuth token, etc.) whose `Debug` and `Display`
/// implementations always emit `[REDACTED]`.
///
/// The underlying value can only be accessed explicitly via [`SecretString::expose`].
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Wrap a sensitive string value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Explicitly expose the underlying secret string slice.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the underlying secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the byte length of the underlying secret.
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    #[allow(dead_code)]
    struct CredentialHolder {
        provider: String,
        token: SecretString,
    }

    #[test]
    fn display_and_debug_always_redact() {
        let secret = SecretString::new("sk-test-super-secret-value-12345");
        assert_eq!(format!("{secret}"), REDACTED);
        assert_eq!(format!("{secret:?}"), REDACTED);
        assert_eq!(format!("{secret:#?}"), REDACTED);
        assert!(!format!("{secret}").contains("super-secret"));
        assert!(!format!("{secret:?}").contains("super-secret"));
    }

    #[test]
    fn expose_returns_original_secret() {
        let secret = SecretString::from("ghp_example_token_999");
        assert_eq!(secret.expose(), "ghp_example_token_999");
        assert_eq!(secret.len(), 21);
        assert!(!secret.is_empty());
    }

    #[test]
    fn nested_struct_debug_never_leaks_secret() {
        let holder = CredentialHolder {
            provider: "example".to_owned(),
            token: SecretString::new("top-secret-key"),
        };
        let rendered = format!("{holder:?}");
        assert!(rendered.contains(REDACTED));
        assert!(!rendered.contains("top-secret-key"));
    }

    #[test]
    fn empty_secret_still_redacts() {
        let secret = SecretString::from(String::new());
        assert!(secret.is_empty());
        assert_eq!(format!("{secret}"), REDACTED);
        assert_eq!(format!("{secret:?}"), REDACTED);
    }
}
