//! Password-encrypted archive of profiles, groups and, on request, their
//! saved secrets (ADR 0023).
//!
//! Layout: a 49-byte header, then the AES-256-GCM ciphertext and tag of a
//! JSON payload. The whole header is authenticated as associated data.
//!
//! | Bytes | Content |
//! |---|---|
//! | 8 | magic `PEARLARC` |
//! | 1 | version (1) |
//! | 4, 4, 4 | Argon2id memory (KiB), passes, lanes (little endian) |
//! | 16 | salt |
//! | 12 | nonce |
//!
//! The key is derived from the password with Argon2id. Costs read from a
//! file are bounded, so that a crafted archive cannot ask for unbounded
//! memory or time.

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use argon2::{Algorithm, Argon2, Params, Version};
use domain::{ConnectionGroup, ConnectionProfile, ProfileId, SecretString};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::{ExportFile, ImportError, export_file};

const MAGIC: &[u8; 8] = b"PEARLARC";
const ARCHIVE_VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const HEADER_LEN: usize = MAGIC.len() + 1 + 12 + SALT_LEN + NONCE_LEN;

/// Argon2id costs written by exports: 64 MiB, 3 passes, 1 lane.
const COSTS: Costs = Costs {
    memory_kib: 64 * 1024,
    passes: 3,
    lanes: 1,
};
/// Largest costs accepted from a file.
const MAX_MEMORY_KIB: u32 = 256 * 1024;
const MAX_PASSES: u32 = 10;
const MAX_LANES: u32 = 4;

/// File name extension of archives.
pub const ARCHIVE_EXTENSION: &str = "psrc";
/// Shortest password accepted for a new archive, in characters.
pub const MIN_PASSWORD_CHARS: usize = 8;
/// Maximum archive size.
pub const MAX_ARCHIVE_BYTES: usize = 4 * 1024 * 1024;

/// Why an archive cannot be written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArchiveError {
    /// The password is too short.
    #[error("the archive password must have at least {MIN_PASSWORD_CHARS} characters")]
    PasswordTooShort,
    /// Random generation, key derivation or encryption failed.
    #[error("the archive could not be encrypted")]
    Crypto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Costs {
    memory_kib: u32,
    passes: u32,
    lanes: u32,
}

#[derive(Serialize)]
struct PayloadOut<'a> {
    export: ExportFile,
    secrets: Vec<SecretOut<'a>>,
    /// Left out when empty, so that archives without gateway passwords
    /// stay readable by earlier versions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    gateway_secrets: Vec<SecretOut<'a>>,
}

#[derive(Serialize)]
struct SecretOut<'a> {
    profile: ProfileId,
    value: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PayloadIn {
    export: ExportFile,
    #[serde(default)]
    secrets: Vec<SecretIn>,
    #[serde(default)]
    gateway_secrets: Vec<SecretIn>,
}

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct SecretIn {
    #[zeroize(skip)]
    profile: ProfileId,
    value: String,
}

/// Secrets carried by an archive, by profile identifier in the file.
#[derive(Debug, Default)]
pub struct ArchiveSecrets {
    /// Saved passwords and key passphrases of the profiles.
    pub profile: Vec<(ProfileId, SecretString)>,
    /// Saved passwords of RD Gateways with their own credentials
    /// (ADR 0024).
    pub gateway: Vec<(ProfileId, SecretString)>,
}

impl ArchiveSecrets {
    /// Number of secrets.
    pub fn len(&self) -> usize {
        self.profile.len() + self.gateway.len()
    }

    /// Whether there is no secret.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Content of an opened archive.
pub(super) struct Opened {
    pub(super) export: ExportFile,
    pub(super) secrets: ArchiveSecrets,
}

/// Whether `bytes` start like an archive (rather than a JSON export).
pub fn is_archive(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

/// Encrypts profiles, groups and `secrets` (by profile) with `password`.
pub fn seal(
    profiles: &[ConnectionProfile],
    groups: &[ConnectionGroup],
    secrets: &ArchiveSecrets,
    password: &SecretString,
) -> Result<Vec<u8>, ArchiveError> {
    seal_with(profiles, groups, secrets, password, COSTS)
}

fn secrets_out(secrets: &[(ProfileId, SecretString)]) -> Vec<SecretOut<'_>> {
    secrets
        .iter()
        .map(|(profile, secret)| SecretOut {
            profile: *profile,
            value: secret.expose(),
        })
        .collect()
}

fn seal_with(
    profiles: &[ConnectionProfile],
    groups: &[ConnectionGroup],
    secrets: &ArchiveSecrets,
    password: &SecretString,
    costs: Costs,
) -> Result<Vec<u8>, ArchiveError> {
    if password.expose().chars().count() < MIN_PASSWORD_CHARS {
        return Err(ArchiveError::PasswordTooShort);
    }
    let payload = PayloadOut {
        export: export_file(profiles, groups),
        secrets: secrets_out(&secrets.profile),
        gateway_secrets: secrets_out(&secrets.gateway),
    };
    // Sized first, so that the buffer holding the secrets never grows (a
    // reallocation would leave a copy behind).
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, &payload).map_err(|_| ArchiveError::Crypto)?;
    let mut plain = Zeroizing::new(Vec::with_capacity(counter.0));
    serde_json::to_writer(&mut *plain, &payload).map_err(|_| ArchiveError::Crypto)?;

    let mut salt = [0u8; SALT_LEN];
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut salt).map_err(|_| ArchiveError::Crypto)?;
    getrandom::fill(&mut nonce).map_err(|_| ArchiveError::Crypto)?;
    let mut out = Vec::with_capacity(HEADER_LEN + plain.len() + 16);
    out.extend_from_slice(MAGIC);
    out.push(ARCHIVE_VERSION);
    out.extend_from_slice(&costs.memory_kib.to_le_bytes());
    out.extend_from_slice(&costs.passes.to_le_bytes());
    out.extend_from_slice(&costs.lanes.to_le_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);

    let key = derive_key(password, &salt, costs).ok_or(ArchiveError::Crypto)?;
    let cipher = Aes256Gcm::new_from_slice(&key[..]).map_err(|_| ArchiveError::Crypto)?;
    let sealed = cipher
        .encrypt(
            &nonce.into(),
            Payload {
                msg: &plain,
                aad: &out,
            },
        )
        .map_err(|_| ArchiveError::Crypto)?;
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// Decrypts and parses an archive. A wrong password and a damaged file
/// cannot be told apart.
pub(super) fn open(bytes: &[u8], password: &SecretString) -> Result<Opened, ImportError> {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(ImportError::TooLarge);
    }
    if password.expose().is_empty() {
        return Err(ImportError::PasswordRequired);
    }
    if bytes.len() < HEADER_LEN || !is_archive(bytes) {
        return Err(ImportError::Malformed("truncated archive".to_owned()));
    }
    let (header, sealed) = bytes.split_at(HEADER_LEN);
    let version = header[MAGIC.len()];
    if version != ARCHIVE_VERSION {
        return Err(ImportError::UnsupportedVersion(u32::from(version)));
    }
    let word = |at: usize| {
        let mut le = [0u8; 4];
        le.copy_from_slice(&header[at..at + 4]);
        u32::from_le_bytes(le)
    };
    let costs = Costs {
        memory_kib: word(9),
        passes: word(13),
        lanes: word(17),
    };
    if costs.memory_kib > MAX_MEMORY_KIB || costs.passes > MAX_PASSES || costs.lanes > MAX_LANES {
        return Err(ImportError::Malformed(
            "archive key costs out of range".to_owned(),
        ));
    }
    let salt = &header[21..21 + SALT_LEN];
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&header[21 + SALT_LEN..]);

    let key = derive_key(password, salt, costs)
        .ok_or_else(|| ImportError::Malformed("invalid archive key costs".to_owned()))?;
    let cipher = Aes256Gcm::new_from_slice(&key[..])
        .map_err(|_| ImportError::Malformed("invalid archive key".to_owned()))?;
    let plain = Zeroizing::new(
        cipher
            .decrypt(
                &nonce.into(),
                Payload {
                    msg: sealed,
                    aad: header,
                },
            )
            .map_err(|_| ImportError::WrongPassword)?,
    );
    let payload: PayloadIn = serde_json::from_slice(&plain)
        .map_err(|e| ImportError::Malformed(e.to_string().chars().take(200).collect()))?;
    let mut payload = payload;
    if payload.secrets.len() > super::MAX_PROFILES || payload.gateway_secrets.len() > super::MAX_PROFILES {
        return Err(ImportError::TooManyEntries);
    }
    // Not filtered here: the credential store refuses what it cannot keep,
    // and the import counts it as not saved.
    let take = |secrets: &mut Vec<SecretIn>| -> Vec<(ProfileId, SecretString)> {
        secrets
            .iter_mut()
            .map(|s| (s.profile, SecretString::new(std::mem::take(&mut s.value))))
            .collect()
    };
    let secrets = ArchiveSecrets {
        profile: take(&mut payload.secrets),
        gateway: take(&mut payload.gateway_secrets),
    };
    Ok(Opened {
        export: payload.export,
        secrets,
    })
}

fn derive_key(password: &SecretString, salt: &[u8], costs: Costs) -> Option<Zeroizing<[u8; 32]>> {
    let params = Params::new(costs.memory_kib, costs.passes, costs.lanes, Some(32)).ok()?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.expose().as_bytes(), salt, &mut key[..])
        .ok()?;
    Some(key)
}

/// Counts the bytes written to it.
struct Counter(usize);

impl std::io::Write for Counter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use domain::{ConnectionOptions, GroupId, ProfileDraft, SshOptions};
    use time::OffsetDateTime;

    use super::*;

    /// Cheap costs: the tests run without optimisations.
    const TEST_COSTS: Costs = Costs {
        memory_kib: 64,
        passes: 1,
        lanes: 1,
    };

    fn profile() -> ConnectionProfile {
        ProfileDraft {
            name: "ssh".into(),
            host: "host.example.test".into(),
            port: 22,
            username: "user".into(),
            group_id: None,
            tags: vec![],
            options: ConnectionOptions::Ssh(SshOptions::default()),
        }
        .into_new_profile(OffsetDateTime::UNIX_EPOCH)
        .expect("valid")
    }

    fn sealed(password: &str) -> (ConnectionProfile, Vec<u8>) {
        let p = profile();
        let group = ConnectionGroup {
            id: GroupId::new(),
            name: "Lab".into(),
        };
        let secrets = ArchiveSecrets {
            profile: vec![(p.id, SecretString::from("test-secret-value"))],
            gateway: vec![(p.id, SecretString::from("test-gateway-value"))],
        };
        let bytes = seal_with(
            std::slice::from_ref(&p),
            &[group],
            &secrets,
            &SecretString::from(password),
            TEST_COSTS,
        )
        .expect("seal");
        (p, bytes)
    }

    #[test]
    fn archive_round_trips_with_its_secrets() {
        let (p, bytes) = sealed("correct horse");
        assert!(is_archive(&bytes));
        // Nothing readable is left in the file.
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("test-secret-value"));
        assert!(!text.contains("test-gateway-value"));
        assert!(!text.contains("host.example.test"));
        let opened = open(&bytes, &SecretString::from("correct horse")).expect("open");
        assert_eq!(opened.export.profiles.len(), 1);
        assert_eq!(opened.export.groups.len(), 1);
        assert_eq!(opened.secrets.len(), 2);
        assert_eq!(opened.secrets.profile[0].0, p.id);
        assert_eq!(opened.secrets.profile[0].1.expose(), "test-secret-value");
        assert_eq!(opened.secrets.gateway[0].0, p.id);
        assert_eq!(opened.secrets.gateway[0].1.expose(), "test-gateway-value");
    }

    #[test]
    fn archives_without_gateway_passwords_keep_the_former_payload() {
        let p = profile();
        let password = SecretString::from("correct horse");
        let secrets = ArchiveSecrets {
            profile: vec![(p.id, SecretString::from("pw"))],
            gateway: Vec::new(),
        };
        let bytes = seal_with(std::slice::from_ref(&p), &[], &secrets, &password, TEST_COSTS).expect("seal");
        let (header, sealed) = bytes.split_at(HEADER_LEN);
        let key = derive_key(&password, &header[21..21 + SALT_LEN], TEST_COSTS).expect("key");
        let cipher = Aes256Gcm::new_from_slice(&key[..]).expect("cipher");
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&header[21 + SALT_LEN..]);
        let plain = cipher
            .decrypt(
                &nonce.into(),
                Payload {
                    msg: sealed,
                    aad: header,
                },
            )
            .expect("decrypt");
        // Earlier versions refuse unknown fields: none is written.
        assert!(!String::from_utf8_lossy(&plain).contains("gateway_secrets"));
        let opened = open(&bytes, &password).expect("open");
        assert!(opened.secrets.gateway.is_empty());
        assert_eq!(opened.secrets.profile.len(), 1);
    }

    #[test]
    fn wrong_password_and_tampering_are_refused() {
        let (_, bytes) = sealed("correct horse");
        assert!(matches!(
            open(&bytes, &SecretString::from("wrong horse")),
            Err(ImportError::WrongPassword)
        ));
        assert!(matches!(
            open(&bytes, &SecretString::from("")),
            Err(ImportError::PasswordRequired)
        ));
        // Any changed byte, in the header (authenticated) or the body.
        for at in [MAGIC.len() + 5, 30, bytes.len() - 1] {
            let mut tampered = bytes.clone();
            tampered[at] ^= 1;
            assert!(
                open(&tampered, &SecretString::from("correct horse")).is_err(),
                "byte {at}"
            );
        }
    }

    #[test]
    fn long_secrets_are_kept() {
        // The credential store keeps up to 4 KiB: the archive drops nothing.
        let p = profile();
        let long = "x".repeat(4000);
        let password = SecretString::from("correct horse");
        let bytes = seal_with(
            std::slice::from_ref(&p),
            &[],
            &ArchiveSecrets {
                profile: vec![(p.id, SecretString::from(long.as_str()))],
                gateway: Vec::new(),
            },
            &password,
            TEST_COSTS,
        )
        .expect("seal");
        let opened = open(&bytes, &password).expect("open");
        assert_eq!(opened.secrets.profile[0].1.expose(), long);
    }

    #[test]
    fn short_passwords_are_refused() {
        let p = profile();
        assert_eq!(
            seal_with(
                &[p],
                &[],
                &ArchiveSecrets::default(),
                &SecretString::from("short"),
                TEST_COSTS
            )
            .err(),
            Some(ArchiveError::PasswordTooShort)
        );
    }

    #[test]
    fn malformed_and_oversized_archives_are_refused() {
        let password = SecretString::from("correct horse");
        assert!(matches!(
            open(&MAGIC[..], &password),
            Err(ImportError::Malformed(_))
        ));
        let big = [MAGIC.as_slice(), &vec![0u8; MAX_ARCHIVE_BYTES]].concat();
        assert_eq!(open(&big, &password).err(), Some(ImportError::TooLarge));
        // Costs above the bounds are refused before any key derivation.
        let (_, mut bytes) = sealed("correct horse");
        bytes[9..13].copy_from_slice(&(MAX_MEMORY_KIB + 1).to_le_bytes());
        assert!(matches!(open(&bytes, &password), Err(ImportError::Malformed(_))));
        let mut bytes = sealed("correct horse").1;
        bytes[MAGIC.len()] = 9;
        assert_eq!(
            open(&bytes, &password).err(),
            Some(ImportError::UnsupportedVersion(9))
        );
    }

    #[test]
    fn archived_local_terminals_with_a_custom_command_are_not_imported() {
        let profiles = crate::import_export::tests::local_profiles();
        let secrets = ArchiveSecrets {
            profile: vec![(profiles[1].id, SecretString::from("unused"))],
            gateway: Vec::new(),
        };
        let password = SecretString::from("correct horse");
        let bytes = seal_with(&profiles, &[], &secrets, &password, TEST_COSTS).expect("seal");
        let opened = open(&bytes, &password).expect("open");
        let plan = crate::import_export::plan_file(
            opened.export,
            &std::collections::HashSet::new(),
            &std::collections::HashSet::new(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("plan");
        crate::import_export::tests::assert_custom_command_skipped(&plan, &profiles);
    }
}
