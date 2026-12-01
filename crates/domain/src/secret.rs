//! Secret wrapper that never prints its content and wipes memory on drop.

use std::fmt;

use zeroize::Zeroizing;

/// A secret string (password, passphrase, token).
///
/// * `Debug` and `Display` never reveal the content.
/// * The buffer is zeroed on drop (best effort: copies made by other
///   libraries are outside our control).
/// * It deliberately does not implement `Serialize`, so it cannot end up in
///   SQLite, TOML, JSON exports or logs by accident.
#[derive(Clone, Default)]
pub struct SecretString(Zeroizing<String>);

impl SecretString {
    /// Wraps a secret value.
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// Returns the secret. Callers must not log or persist the result.
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    /// Returns `true` when the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self::new(value.to_owned())
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        // Constant-time comparison is not required for in-process equality
        // checks (used by tests and change detection only).
        self.0.as_str() == other.0.as_str()
    }
}

impl Eq for SecretString {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_display_are_redacted() {
        let secret = SecretString::from("hunter2");
        assert!(!format!("{secret:?}").contains("hunter2"));
        assert!(!format!("{secret}").contains("hunter2"));
        assert_eq!(secret.expose(), "hunter2");
    }

    #[test]
    fn redaction_applies_inside_containers() {
        let secret = Some(SecretString::from("p4ss"));
        assert!(!format!("{secret:?}").contains("p4ss"));
    }
}
