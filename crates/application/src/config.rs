//! Non-sensitive application configuration (`config.toml`).

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Maximum accepted configuration file size.
pub const MAX_CONFIG_BYTES: u64 = 64 * 1024;

/// Resource limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Maximum number of simultaneous sessions.
    pub max_sessions: usize,
    /// Seconds a trust prompt waits for an answer before rejecting.
    pub prompt_timeout_secs: u64,
    /// Seconds allowed for an engine to stop.
    pub stop_timeout_secs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_sessions: 32,
            prompt_timeout_secs: 300,
            stop_timeout_secs: 5,
        }
    }
}

/// Logging options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Logging {
    /// `tracing` filter directive (e.g. `info`, `debug`).
    pub level: String,
    /// Number of daily log files kept.
    pub max_files: usize,
}

impl Default for Logging {
    fn default() -> Self {
        Self {
            level: "info".to_owned(),
            max_files: 7,
        }
    }
}

/// Update options (ADR 0018).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Updates {
    /// Ask GitHub for a newer release once per start.
    pub check_at_startup: bool,
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            check_at_startup: true,
        }
    }
}

/// Application configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    /// Limits.
    pub limits: Limits,
    /// Logging.
    pub logging: Logging,
    /// Updates.
    pub updates: Updates,
}

/// Configuration errors.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("cannot read the configuration file: {0}")]
    Io(#[from] std::io::Error),
    /// The file is too large.
    #[error("the configuration file is larger than {MAX_CONFIG_BYTES} bytes")]
    TooLarge,
    /// Invalid TOML or unknown keys.
    #[error("invalid configuration: {0}")]
    Parse(#[from] toml::de::Error),
    /// A value is out of range.
    #[error("invalid configuration value: {0}")]
    Value(&'static str),
}

impl AppConfig {
    /// Parses and validates a configuration document.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let config: AppConfig = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// Loads the configuration; a missing file yields the defaults.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::metadata(path) {
            Ok(meta) if meta.len() > MAX_CONFIG_BYTES => Err(ConfigError::TooLarge),
            Ok(_) => Self::parse(&std::fs::read_to_string(path)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err.into()),
        }
    }

    /// Checks value ranges.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(1..=256).contains(&self.limits.max_sessions) {
            return Err(ConfigError::Value(
                "limits.max_sessions must be between 1 and 256",
            ));
        }
        if !(10..=3600).contains(&self.limits.prompt_timeout_secs) {
            return Err(ConfigError::Value(
                "limits.prompt_timeout_secs must be between 10 and 3600",
            ));
        }
        if !(1..=60).contains(&self.limits.stop_timeout_secs) {
            return Err(ConfigError::Value(
                "limits.stop_timeout_secs must be between 1 and 60",
            ));
        }
        if self.logging.level.is_empty() || self.logging.level.len() > 256 {
            return Err(ConfigError::Value("logging.level is invalid"));
        }
        if !(1..=365).contains(&self.logging.max_files) {
            return Err(ConfigError::Value("logging.max_files must be between 1 and 365"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_document_gives_defaults() {
        assert_eq!(AppConfig::parse("").expect("parse"), AppConfig::default());
    }

    #[test]
    fn update_check_can_be_turned_off() {
        assert!(AppConfig::default().updates.check_at_startup);
        let config = AppConfig::parse(
            "[updates]
check_at_startup = false
",
        )
        .expect("parse");
        assert!(!config.updates.check_at_startup);
        assert!(
            AppConfig::parse(
                "[updates]
unknown = 1
"
            )
            .is_err()
        );
    }

    #[test]
    fn partial_document_is_merged_with_defaults() {
        let config = AppConfig::parse("[limits]\nmax_sessions = 8\n").expect("parse");
        assert_eq!(config.limits.max_sessions, 8);
        assert_eq!(config.limits.prompt_timeout_secs, 300);
    }

    #[test]
    fn unknown_keys_and_bad_values_are_rejected() {
        assert!(AppConfig::parse("[limits]\nunknown = 1\n").is_err());
        assert!(AppConfig::parse("[limits]\nmax_sessions = 0\n").is_err());
        assert!(AppConfig::parse("[logging]\nmax_files = 0\n").is_err());
        assert!(AppConfig::parse("not toml [").is_err());
    }

    #[test]
    fn missing_file_gives_defaults_and_large_file_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        assert_eq!(AppConfig::load(&path).expect("defaults"), AppConfig::default());
        std::fs::write(&path, vec![b'#'; (MAX_CONFIG_BYTES + 1) as usize]).expect("write");
        assert!(matches!(AppConfig::load(&path), Err(ConfigError::TooLarge)));
    }
}
