//! Access to secrets stored in the operating system credential store
//! (Windows Credential Manager, macOS Keychain, Secret Service on Linux).
//!
//! Secrets are addressed by [`CredentialKey`], derived from the profile
//! identifier. The rest of the application only stores a boolean telling
//! whether a secret exists; secrets never reach SQLite, TOML, JSON or logs.
//!
//! All calls may block (D-Bus, Keychain prompts): callers must run them off
//! the UI thread.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use domain::{ProfileId, SecretString};

/// Service name used in the OS credential store.
pub const SERVICE: &str = "remote-manager";

/// Maximum secret length accepted, in bytes.
pub const MAX_SECRET_BYTES: usize = 4096;

/// Which secret of a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKind {
    /// Login password (SSH password auth, RDP).
    Password,
    /// Private key passphrase (SSH public key auth).
    KeyPassphrase,
}

/// Address of a secret in the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CredentialKey {
    /// Profile.
    pub profile: ProfileId,
    /// Secret kind.
    pub kind: SecretKind,
}

impl CredentialKey {
    /// Key of a profile's password.
    pub fn password(profile: ProfileId) -> Self {
        Self {
            profile,
            kind: SecretKind::Password,
        }
    }

    /// Key of a profile's private key passphrase.
    pub fn key_passphrase(profile: ProfileId) -> Self {
        Self {
            profile,
            kind: SecretKind::KeyPassphrase,
        }
    }

    /// Account name used in the OS store. Contains no user data besides the
    /// random profile identifier.
    pub fn account(&self) -> String {
        let kind = match self.kind {
            SecretKind::Password => "password",
            SecretKind::KeyPassphrase => "key-passphrase",
        };
        format!("profile:{}:{kind}", self.profile)
    }
}

/// Credential store errors. They never contain secret material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    /// No credential store is available (e.g. no Secret Service running).
    #[error("the system credential store is unavailable")]
    Unavailable,
    /// The store refused access (locked keychain, denied prompt).
    #[error("access to the system credential store was denied")]
    AccessDenied,
    /// The secret is too long or has an invalid encoding.
    #[error("the secret is too long or invalid")]
    InvalidSecret,
    /// Other platform failure.
    #[error("the system credential store reported an error")]
    Platform,
}

/// Abstraction over a credential store.
pub trait CredentialStore: Send + Sync + 'static {
    /// Reads a secret. `Ok(None)` when absent.
    fn get(&self, key: CredentialKey) -> Result<Option<SecretString>, CredentialError>;
    /// Stores or replaces a secret.
    fn set(&self, key: CredentialKey, secret: &SecretString) -> Result<(), CredentialError>;
    /// Deletes a secret. Deleting an absent secret succeeds.
    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError>;
}

fn validate(secret: &SecretString) -> Result<(), CredentialError> {
    if secret.expose().len() > MAX_SECRET_BYTES || secret.expose().contains('\0') {
        return Err(CredentialError::InvalidSecret);
    }
    Ok(())
}

/// Store backed by the operating system (via the `keyring` crate).
#[derive(Debug, Default)]
pub struct KeyringStore;

impl KeyringStore {
    fn entry(key: CredentialKey) -> Result<keyring::Entry, CredentialError> {
        keyring::Entry::new(SERVICE, &key.account()).map_err(map_keyring_error)
    }
}

// Never format the source error: `BadEncoding` carries the raw secret bytes.
fn map_keyring_error(err: keyring::Error) -> CredentialError {
    let mapped = match err {
        keyring::Error::NoStorageAccess(_) => CredentialError::AccessDenied,
        keyring::Error::PlatformFailure(_) => CredentialError::Unavailable,
        keyring::Error::BadEncoding(_) | keyring::Error::TooLong(..) | keyring::Error::Invalid(..) => {
            CredentialError::InvalidSecret
        }
        _ => CredentialError::Platform,
    };
    tracing::warn!(error = %mapped, "credential store operation failed");
    mapped
}

impl CredentialStore for KeyringStore {
    fn get(&self, key: CredentialKey) -> Result<Option<SecretString>, CredentialError> {
        match Self::entry(key)?.get_password() {
            Ok(secret) => Ok(Some(SecretString::new(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(map_keyring_error(err)),
        }
    }

    fn set(&self, key: CredentialKey, secret: &SecretString) -> Result<(), CredentialError> {
        validate(secret)?;
        Self::entry(key)?
            .set_password(secret.expose())
            .map_err(map_keyring_error)
    }

    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(map_keyring_error(err)),
        }
    }
}

/// In-memory store for tests and for sessions where the user chose not to
/// persist secrets. Contents are wiped on drop.
#[derive(Debug, Default)]
pub struct MemoryStore {
    secrets: Mutex<HashMap<CredentialKey, SecretString>>,
    unavailable: bool,
}

impl MemoryStore {
    /// A store whose every operation fails with `Unavailable` (tests).
    pub fn unavailable() -> Self {
        Self {
            secrets: Mutex::default(),
            unavailable: true,
        }
    }

    fn check(&self) -> Result<(), CredentialError> {
        if self.unavailable {
            Err(CredentialError::Unavailable)
        } else {
            Ok(())
        }
    }
}

impl CredentialStore for MemoryStore {
    fn get(&self, key: CredentialKey) -> Result<Option<SecretString>, CredentialError> {
        self.check()?;
        Ok(self
            .secrets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned())
    }

    fn set(&self, key: CredentialKey, secret: &SecretString) -> Result<(), CredentialError> {
        self.check()?;
        validate(secret)?;
        self.secrets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, secret.clone());
        Ok(())
    }

    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
        self.check()?;
        self.secrets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip() {
        let store = MemoryStore::default();
        let key = CredentialKey::password(ProfileId::new());
        assert_eq!(store.get(key), Ok(None));
        store.set(key, &SecretString::from("s3cret")).expect("set");
        assert_eq!(
            store.get(key).expect("get").as_ref().map(SecretString::expose),
            Some("s3cret")
        );
        // Different kind, different slot.
        assert_eq!(store.get(CredentialKey::key_passphrase(key.profile)), Ok(None));
        store.delete(key).expect("delete");
        store.delete(key).expect("delete twice");
        assert_eq!(store.get(key), Ok(None));
    }

    #[test]
    fn oversized_or_nul_secrets_are_rejected() {
        let store = MemoryStore::default();
        let key = CredentialKey::password(ProfileId::new());
        let big = SecretString::new("x".repeat(MAX_SECRET_BYTES + 1));
        assert_eq!(store.set(key, &big), Err(CredentialError::InvalidSecret));
        assert_eq!(
            store.set(key, &SecretString::from("a\0b")),
            Err(CredentialError::InvalidSecret)
        );
    }

    #[test]
    fn unavailable_store_reports_errors() {
        let store = MemoryStore::unavailable();
        let key = CredentialKey::password(ProfileId::new());
        assert_eq!(store.get(key), Err(CredentialError::Unavailable));
    }

    #[test]
    fn account_names_contain_only_the_profile_id() {
        let id = ProfileId::new();
        assert_eq!(
            CredentialKey::password(id).account(),
            format!("profile:{id}:password")
        );
        assert_eq!(
            CredentialKey::key_passphrase(id).account(),
            format!("profile:{id}:key-passphrase")
        );
    }

    #[test]
    fn errors_do_not_leak_secret_bytes() {
        let err = map_keyring_error(keyring::Error::BadEncoding(b"topsecret".to_vec()));
        assert!(!format!("{err:?} {err}").contains("topsecret"));
    }
}
