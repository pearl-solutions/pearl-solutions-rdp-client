//! Access to secrets stored in the operating system credential store
//! (Windows Credential Manager, macOS Keychain, Secret Service on Linux).
//!
//! Secrets are addressed by [`CredentialKey`], derived from the profile
//! identifier. The rest of the application only stores a boolean telling
//! whether a secret exists; secrets never reach SQLite, TOML, JSON or logs.
//!
//! All calls may block (D-Bus, Keychain prompts): callers must run them off
//! the UI thread.
//!
//! Secrets saved under the former product name (service [`LEGACY_SERVICE`])
//! are moved to [`SERVICE`] the first time they are read, through
//! [`MigratingStore`] (ADR 0016).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use domain::{ProfileId, SecretString};

/// Service name used in the OS credential store.
pub const SERVICE: &str = "pearl-solutions-remote-client";
/// Service name used before the product was renamed (Remote Manager).
pub const LEGACY_SERVICE: &str = "remote-manager";

/// Maximum secret length accepted, in bytes.
pub const MAX_SECRET_BYTES: usize = 4096;

/// Which secret of a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKind {
    /// Login password (SSH password auth, RDP).
    Password,
    /// Private key passphrase (SSH public key auth).
    KeyPassphrase,
    /// Password of an RDP profile's gateway when it does not use the
    /// session's credentials (ADR 0024).
    GatewayPassword,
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

    /// Key of the password of a profile's RD Gateway.
    pub fn gateway_password(profile: ProfileId) -> Self {
        Self {
            profile,
            kind: SecretKind::GatewayPassword,
        }
    }

    /// Account name used in the OS store. Contains no user data besides the
    /// random profile identifier.
    pub fn account(&self) -> String {
        let kind = match self.kind {
            SecretKind::Password => "password",
            SecretKind::KeyPassphrase => "key-passphrase",
            SecretKind::GatewayPassword => "gateway-password",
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

/// Store backed by the operating system (via the `keyring` crate), under
/// one service name.
#[derive(Debug, Clone, Copy)]
pub struct KeyringStore {
    service: &'static str,
}

impl KeyringStore {
    /// Store under `service` ([`SERVICE`] for the application).
    pub const fn new(service: &'static str) -> Self {
        Self { service }
    }

    fn entry(&self, key: CredentialKey) -> Result<keyring::Entry, CredentialError> {
        keyring::Entry::new(self.service, &key.account()).map_err(map_keyring_error)
    }
}

impl Default for KeyringStore {
    fn default() -> Self {
        Self::new(SERVICE)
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
        match self.entry(key)?.get_password() {
            Ok(secret) => Ok(Some(SecretString::new(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(map_keyring_error(err)),
        }
    }

    fn set(&self, key: CredentialKey, secret: &SecretString) -> Result<(), CredentialError> {
        validate(secret)?;
        self.entry(key)?
            .set_password(secret.expose())
            .map_err(map_keyring_error)
    }

    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(map_keyring_error(err)),
        }
    }
}

/// Reads secrets from `current` and, when absent there, from `legacy` (the
/// store of a former version). A secret found only in `legacy` is copied to
/// `current` and then removed from `legacy`. Writes go to `current` only (a
/// newer secret in `current` always wins over a stale `legacy` copy);
/// deletions apply to both, so a forgotten secret never comes back.
///
/// Operations are serialized, so a migration in progress (which may wait
/// for a Keychain prompt) can never overwrite a newer secret or bring back
/// a deleted one. Failures of `legacy` never hide a result of `current`:
/// they are logged and treated as "absent".
#[derive(Debug)]
pub struct MigratingStore<C, L> {
    current: C,
    legacy: L,
    serial: Mutex<()>,
}

impl<C: CredentialStore, L: CredentialStore> MigratingStore<C, L> {
    /// Combines the current store and the former one.
    pub fn new(current: C, legacy: L) -> Self {
        Self {
            current,
            legacy,
            serial: Mutex::new(()),
        }
    }

    fn serialize(&self) -> std::sync::MutexGuard<'_, ()> {
        self.serial.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<C: CredentialStore, L: CredentialStore> CredentialStore for MigratingStore<C, L> {
    fn get(&self, key: CredentialKey) -> Result<Option<SecretString>, CredentialError> {
        let _serial = self.serialize();
        if let Some(secret) = self.current.get(key)? {
            return Ok(Some(secret));
        }
        let secret = match self.legacy.get(key) {
            Ok(Some(secret)) => secret,
            Ok(None) => return Ok(None),
            Err(err) => {
                tracing::warn!(error = %err, "could not read the former credential store");
                return Ok(None);
            }
        };
        // Moved only once the copy is saved: a failure keeps the original.
        match self.current.set(key, &secret) {
            Ok(()) => {
                if let Err(err) = self.legacy.delete(key) {
                    tracing::warn!(error = %err, "could not remove a migrated secret from the former store");
                }
            }
            Err(err) => tracing::warn!(error = %err, "could not migrate a saved secret"),
        }
        Ok(Some(secret))
    }

    fn set(&self, key: CredentialKey, secret: &SecretString) -> Result<(), CredentialError> {
        let _serial = self.serialize();
        // `current` is read first, so a stale copy in `legacy` is never
        // used again; it is removed with the secret (`delete`). Not touching
        // `legacy` here avoids an extra Keychain prompt on macOS.
        self.current.set(key, secret)
    }

    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
        let _serial = self.serialize();
        let current = self.current.delete(key);
        if let Err(err) = self.legacy.delete(key) {
            tracing::warn!(error = %err, "could not remove a secret from the former store");
        }
        current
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
    fn secrets_of_the_former_store_are_moved_on_first_read() {
        let store = MigratingStore::new(MemoryStore::default(), MemoryStore::default());
        let key = CredentialKey::password(ProfileId::new());
        store
            .legacy
            .set(key, &SecretString::from("old"))
            .expect("set legacy");
        let read = store.get(key).expect("get");
        assert_eq!(read.as_ref().map(SecretString::expose), Some("old"));
        // Now in the current store only.
        assert_eq!(
            store
                .current
                .get(key)
                .expect("get")
                .as_ref()
                .map(SecretString::expose),
            Some("old")
        );
        assert_eq!(store.legacy.get(key), Ok(None));
        // Absent everywhere.
        assert_eq!(store.get(CredentialKey::key_passphrase(key.profile)), Ok(None));
    }

    #[test]
    fn current_secrets_win_and_deletion_clears_both_stores() {
        let store = MigratingStore::new(MemoryStore::default(), MemoryStore::default());
        let key = CredentialKey::password(ProfileId::new());
        store
            .legacy
            .set(key, &SecretString::from("old"))
            .expect("set legacy");
        store
            .current
            .set(key, &SecretString::from("new"))
            .expect("set current");
        assert_eq!(
            store.get(key).expect("get").as_ref().map(SecretString::expose),
            Some("new")
        );
        store.set(key, &SecretString::from("newer")).expect("set");
        // The stale copy is never read again...
        assert_eq!(
            store.get(key).expect("get").as_ref().map(SecretString::expose),
            Some("newer")
        );
        // ...and deleting removes both copies.
        store.delete(key).expect("delete");
        assert_eq!(store.get(key), Ok(None));
        assert_eq!(store.legacy.get(key), Ok(None));
    }

    #[test]
    fn concurrent_operations_never_resurrect_a_deleted_secret() {
        use std::sync::Arc;
        let store = Arc::new(MigratingStore::new(
            MemoryStore::default(),
            MemoryStore::default(),
        ));
        for round in 0..200 {
            let key = CredentialKey::password(ProfileId::new());
            store
                .legacy
                .set(key, &SecretString::from("old"))
                .expect("set legacy");
            let reader = {
                let store = Arc::clone(&store);
                std::thread::spawn(move || store.get(key))
            };
            store.delete(key).expect("delete");
            reader.join().expect("join").expect("get");
            // Whatever the order, the deletion is final in both stores.
            if round % 2 == 0 {
                store.delete(key).expect("delete again");
            }
            let left = store.current.get(key).expect("get");
            let legacy = store.legacy.get(key).expect("get");
            assert!(left.is_none() || legacy.is_none(), "never a copy in both stores");
            if left.is_some() {
                // Only possible when the read finished before the deletion
                // started; the deletion then removed it.
                panic!("a deleted secret came back");
            }
        }
    }

    #[test]
    fn an_unavailable_former_store_never_hides_results() {
        let store = MigratingStore::new(MemoryStore::default(), MemoryStore::unavailable());
        let key = CredentialKey::password(ProfileId::new());
        assert_eq!(store.get(key), Ok(None));
        store.set(key, &SecretString::from("s")).expect("set");
        assert!(store.get(key).expect("get").is_some());
        store.delete(key).expect("delete");
        // An unavailable current store is still reported.
        let broken = MigratingStore::new(MemoryStore::unavailable(), MemoryStore::default());
        assert_eq!(broken.get(key), Err(CredentialError::Unavailable));
    }

    #[test]
    fn a_failed_migration_keeps_the_former_secret() {
        let store = MigratingStore::new(MemoryStore::default(), MemoryStore::default());
        let key = CredentialKey::password(ProfileId::new());
        // Too long for the current store's validation: cannot be copied.
        let big = SecretString::new("x".repeat(MAX_SECRET_BYTES + 1));
        store.legacy.secrets.lock().expect("lock").insert(key, big);
        assert!(store.get(key).expect("get").is_some());
        assert!(store.legacy.get(key).expect("get").is_some());
    }

    #[test]
    fn service_names_differ() {
        assert_ne!(SERVICE, LEGACY_SERVICE);
        assert_eq!(KeyringStore::default().service, SERVICE);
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
        assert_eq!(
            CredentialKey::gateway_password(id).account(),
            format!("profile:{id}:gateway-password")
        );
    }

    #[test]
    fn errors_do_not_leak_secret_bytes() {
        let err = map_keyring_error(keyring::Error::BadEncoding(b"topsecret".to_vec()));
        assert!(!format!("{err:?} {err}").contains("topsecret"));
    }
}
