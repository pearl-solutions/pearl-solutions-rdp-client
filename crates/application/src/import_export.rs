//! Versioned JSON import/export of profiles and groups, and the
//! password-encrypted archive built on it ([`archive`], ADR 0023).
//!
//! * JSON exports never contain secrets. Only an encrypted archive can
//!   carry saved secrets, when the user asks for it.
//! * Imports are size-limited, strictly validated (unknown fields are
//!   rejected) and never overwrite existing profiles: a conflicting
//!   identifier is replaced by a fresh one.
//! * Imported RDP profiles never enable a redirection: audio playback,
//!   clipboard sharing and file copy-paste are turned off and must be
//!   enabled again by the user in the profile editor (ADR 0012, ADR 0013).
//! * Imported FTP profiles always use explicit TLS: a file can never select
//!   plain FTP (ADR 0022). The user chooses it again in the editor, behind
//!   its warning.
//! * Local terminal profiles that run a custom program are skipped, with a
//!   reason in the report: a file must never bring in a command to run
//!   (ADR 0025). The default shell and WSL distributions are imported.
//!
//! Exports keep the stored values. Saved workspaces are not exported.

use std::collections::HashSet;

pub mod archive;
pub mod bulk;

use domain::{
    ConnectionGroup, ConnectionOptions, ConnectionProfile, GroupId, LocalShell, ProfileDraft, ProfileId,
    SecretString,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// Format identifier written by exports.
pub const FORMAT: &str = "pearl-solutions-remote-client.profiles";
/// Format identifier of exports made under the former product name
/// (Remote Manager); still accepted by imports.
pub const LEGACY_FORMAT: &str = "remote-manager.profiles";
/// Current format version.
pub const VERSION: u32 = 1;
/// Maximum import file size.
pub const MAX_IMPORT_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of profiles in one file.
pub const MAX_PROFILES: usize = 5000;
/// Maximum number of groups in one file.
pub const MAX_GROUPS: usize = 500;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportFile {
    format: String,
    version: u32,
    #[serde(default)]
    groups: Vec<ExportGroup>,
    #[serde(default)]
    profiles: Vec<ExportProfile>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportGroup {
    id: GroupId,
    name: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportProfile {
    id: ProfileId,
    name: String,
    host: String,
    port: u16,
    username: String,
    #[serde(default)]
    group_id: Option<GroupId>,
    #[serde(default)]
    tags: Vec<String>,
    options: ConnectionOptions,
}

/// Serializes profiles and groups. Secrets are never included.
pub fn export(
    profiles: &[ConnectionProfile],
    groups: &[ConnectionGroup],
) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&export_file(profiles, groups))
}

fn export_file(profiles: &[ConnectionProfile], groups: &[ConnectionGroup]) -> ExportFile {
    ExportFile {
        format: FORMAT.to_owned(),
        version: VERSION,
        groups: groups
            .iter()
            .map(|g| ExportGroup {
                id: g.id,
                name: g.name.clone(),
            })
            .collect(),
        profiles: profiles
            .iter()
            .map(|p| ExportProfile {
                id: p.id,
                name: p.name.clone(),
                host: p.host.clone(),
                port: p.port,
                username: p.username.clone(),
                group_id: p.group_id,
                tags: p.tags.clone(),
                options: p.options.clone(),
            })
            .collect(),
    }
}

/// Import errors that reject the whole file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImportError {
    /// The file is too large.
    #[error("the file is larger than {MAX_IMPORT_BYTES} bytes")]
    TooLarge,
    /// Not valid JSON or unexpected structure.
    #[error("the file is not a valid profile export: {0}")]
    Malformed(String),
    /// Wrong format identifier.
    #[error("the file is not a Pearl Solutions Remote Client profile export")]
    WrongFormat,
    /// Unsupported version.
    #[error("unsupported export version {0}")]
    UnsupportedVersion(u32),
    /// Too many entries.
    #[error("the file contains too many profiles or groups")]
    TooManyEntries,
    /// Unsupported or invalid bulk selection. The reason contains no file data.
    #[error("{0}")]
    Bulk(&'static str),
    /// The file is an encrypted archive and no password was given.
    #[error("this archive is encrypted: enter its password")]
    PasswordRequired,
    /// Wrong archive password, or a damaged archive.
    #[error("wrong password, or the archive is damaged")]
    WrongPassword,
}

/// Why a local terminal running a program (a detected shell or a custom
/// command) is not imported.
pub const CUSTOM_COMMAND_SKIPPED: &str = "a local terminal that runs a program (a detected shell or a \
     custom command) is not imported; create it again in the editor";

/// A rejected entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectedEntry {
    /// Index of the profile in the file.
    pub index: usize,
    /// Reason (safe to display).
    pub reason: String,
}

/// Result of parsing an import file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportPlan {
    /// Groups to create.
    pub groups: Vec<ConnectionGroup>,
    /// Valid profiles to create (fresh identifiers where needed).
    pub profiles: Vec<ConnectionProfile>,
    /// Profiles whose identifier conflicted and was replaced.
    pub renamed_ids: usize,
    /// Identifier in the file of each entry of `profiles`.
    pub file_ids: Vec<ProfileId>,
    /// Invalid profiles.
    pub rejected: Vec<RejectedEntry>,
}

/// Options of an imported profile: a file must not be able to turn on a
/// redirection that shares local resources with a server, nor to send a
/// password unencrypted.
fn imported_options(options: ConnectionOptions) -> ConnectionOptions {
    match options {
        ConnectionOptions::Rdp(rdp) => ConnectionOptions::Rdp(rdp.without_redirections()),
        ConnectionOptions::Ftp(ftp) => ConnectionOptions::Ftp(ftp.with_tls_forced()),
        other @ (ConnectionOptions::Ssh(_) | ConnectionOptions::Local(_)) => other,
    }
}

/// Parses and validates an import file against existing identifiers.
pub fn plan_import(
    bytes: &[u8],
    existing_profiles: &HashSet<ProfileId>,
    existing_groups: &HashSet<GroupId>,
    now: OffsetDateTime,
) -> Result<ImportPlan, ImportError> {
    if bytes.len() > MAX_IMPORT_BYTES {
        return Err(ImportError::TooLarge);
    }
    let file: ExportFile = serde_json::from_slice(bytes).map_err(|e| {
        // serde_json messages contain positions, not file contents.
        ImportError::Malformed(e.to_string().chars().take(200).collect())
    })?;
    plan_file(file, existing_profiles, existing_groups, now)
}

/// Opens an encrypted archive with `password` and validates its content
/// like [`plan_import`]. Also returns the secrets it carries, by profile
/// identifier in the file (see [`ImportPlan::file_ids`]), gateway
/// passwords included (ADR 0024).
pub fn plan_archive(
    bytes: &[u8],
    password: &SecretString,
    existing_profiles: &HashSet<ProfileId>,
    existing_groups: &HashSet<GroupId>,
    now: OffsetDateTime,
) -> Result<(ImportPlan, archive::ArchiveSecrets), ImportError> {
    let opened = archive::open(bytes, password)?;
    let plan = plan_file(opened.export, existing_profiles, existing_groups, now)?;
    Ok((plan, opened.secrets))
}

/// Validates a parsed export against existing identifiers.
fn plan_file(
    file: ExportFile,
    existing_profiles: &HashSet<ProfileId>,
    existing_groups: &HashSet<GroupId>,
    now: OffsetDateTime,
) -> Result<ImportPlan, ImportError> {
    if file.format != FORMAT && file.format != LEGACY_FORMAT {
        return Err(ImportError::WrongFormat);
    }
    if file.version != VERSION {
        return Err(ImportError::UnsupportedVersion(file.version));
    }
    if file.profiles.len() > MAX_PROFILES || file.groups.len() > MAX_GROUPS {
        return Err(ImportError::TooManyEntries);
    }

    let mut plan = ImportPlan::default();
    let mut known_groups: HashSet<GroupId> = existing_groups.clone();
    for group in file.groups {
        let group = ConnectionGroup {
            id: group.id,
            name: group.name,
        };
        if group.validate().is_ok() && known_groups.insert(group.id) {
            plan.groups.push(group);
        }
    }

    let mut used_ids: HashSet<ProfileId> = existing_profiles.clone();
    for (index, entry) in file.profiles.into_iter().enumerate() {
        if let ConnectionOptions::Local(local) = &entry.options
            && let LocalShell::Program { .. } = local.shell
        {
            plan.rejected.push(RejectedEntry {
                index,
                reason: CUSTOM_COMMAND_SKIPPED.to_owned(),
            });
            continue;
        }
        let group_id = entry.group_id.filter(|g| known_groups.contains(g));
        let draft = ProfileDraft {
            name: entry.name,
            host: entry.host,
            port: entry.port,
            username: entry.username,
            group_id,
            tags: entry.tags,
            options: imported_options(entry.options),
        };
        match draft.into_new_profile(now) {
            Ok(mut profile) => {
                if used_ids.contains(&entry.id) {
                    plan.renamed_ids += 1;
                } else {
                    profile.id = entry.id;
                }
                used_ids.insert(profile.id);
                plan.file_ids.push(entry.id);
                plan.profiles.push(profile);
            }
            Err(err) => plan.rejected.push(RejectedEntry {
                index,
                reason: err.to_string(),
            }),
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use domain::{RdpOptions, SshOptions};

    use super::*;

    fn profile(name: &str, options: ConnectionOptions) -> ConnectionProfile {
        ProfileDraft {
            name: name.into(),
            host: "host.example.test".into(),
            port: options.protocol().default_port(),
            username: "user".into(),
            group_id: None,
            tags: vec!["t".into()],
            options,
        }
        .into_new_profile(OffsetDateTime::UNIX_EPOCH)
        .expect("valid")
    }

    #[test]
    fn export_then_import_round_trips_without_secrets() {
        let mut ssh = profile("ssh", ConnectionOptions::Ssh(SshOptions::default()));
        ssh.has_saved_secret = true;
        let group = ConnectionGroup {
            id: GroupId::new(),
            name: "Lab".into(),
        };
        ssh.group_id = Some(group.id);
        let rdp = profile("rdp", ConnectionOptions::Rdp(RdpOptions::default()));
        let json = export(&[ssh.clone(), rdp.clone()], std::slice::from_ref(&group)).expect("export");
        // Only non-sensitive fields are written; the saved-secret flag is
        // not part of the format.
        assert!(!json.contains("secret"));
        let value: serde_json::Value = serde_json::from_str(&json).expect("json");
        assert_eq!(value["format"], "pearl-solutions-remote-client.profiles");
        let mut keys: Vec<_> = value["profiles"][0]
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "group_id", "host", "id", "name", "options", "port", "tags", "username"
            ]
        );

        let plan = plan_import(
            json.as_bytes(),
            &HashSet::new(),
            &HashSet::new(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("import");
        assert_eq!(plan.groups, vec![group]);
        assert_eq!(plan.profiles.len(), 2);
        assert_eq!(plan.profiles[0].id, ssh.id);
        assert_eq!(plan.profiles[0].group_id, ssh.group_id);
        assert!(!plan.profiles[0].has_saved_secret);
        assert!(plan.rejected.is_empty());
    }

    #[test]
    fn imported_rdp_profiles_never_enable_redirections() {
        let rdp = profile(
            "rdp",
            ConnectionOptions::Rdp(RdpOptions {
                graphics_pipeline: true,
                audio: true,
                clipboard: true,
                clipboard_files: true,
                ..RdpOptions::default()
            }),
        );
        let json = export(std::slice::from_ref(&rdp), &[]).expect("export");
        // The export keeps what the user configured.
        assert!(json.contains("\"clipboard\": true"));
        assert!(json.contains("\"clipboard_files\": true"));
        let plan = plan_import(
            json.as_bytes(),
            &HashSet::new(),
            &HashSet::new(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("import");
        let ConnectionOptions::Rdp(imported) = &plan.profiles[0].options else {
            panic!("rdp options expected");
        };
        assert!(imported.graphics_pipeline);
        assert!(!imported.audio);
        assert!(!imported.clipboard);
        assert!(!imported.clipboard_files);
    }

    #[test]
    fn imported_gateways_are_kept_as_written_and_validated() {
        let options = |host: &str| {
            r#"{"protocol":"rdp","width":1024,"height":768,"domain":null,"security":"nla","connect_timeout_secs":10,"gateway":{"host":"HOST","port":443,"use_session_credentials":false,"username":"gw-user"}}"#.replace("HOST", host)
        };
        let json = format!(
            r#"{{"format":"{FORMAT}","version":1,"profiles":[
            {{"id":"6f1c1f7e-3e1d-4b0a-9c55-2b0e8f0e7a10","name":"ok","host":"a.example.test","port":3389,"username":"","options":{}}},
            {{"id":"6f1c1f7e-3e1d-4b0a-9c55-2b0e8f0e7a11","name":"bad","host":"a.example.test","port":3389,"username":"","options":{}}}
        ]}}"#,
            options("gw.example.test"),
            options("bad gateway"),
        );
        let plan = plan_import(
            json.as_bytes(),
            &HashSet::new(),
            &HashSet::new(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("import");
        assert_eq!(plan.profiles.len(), 1);
        assert_eq!(plan.rejected.len(), 1);
        assert_eq!(plan.rejected[0].index, 1);
        let ConnectionOptions::Rdp(imported) = &plan.profiles[0].options else {
            panic!("rdp options expected");
        };
        let gateway = imported.gateway.as_ref().expect("gateway kept");
        assert_eq!(gateway.host, "gw.example.test");
        assert!(!gateway.use_session_credentials);
        assert_eq!(gateway.username, "gw-user");
    }

    #[test]
    fn conflicting_ids_get_new_ids() {
        let p = profile("ssh", ConnectionOptions::Ssh(SshOptions::default()));
        let json = export(std::slice::from_ref(&p), &[]).expect("export");
        let existing: HashSet<_> = [p.id].into_iter().collect();
        let plan = plan_import(
            json.as_bytes(),
            &existing,
            &HashSet::new(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("import");
        assert_eq!(plan.renamed_ids, 1);
        assert_ne!(plan.profiles[0].id, p.id);
    }

    #[test]
    fn invalid_entries_are_reported_not_imported() {
        // Written with the format identifier of the former product name
        // (Remote Manager), which imports still accept.
        let json = r#"{"format":"remote-manager.profiles","version":1,"profiles":[
            {"id":"6f1c1f7e-3e1d-4b0a-9c55-2b0e8f0e7a10","name":"ok","host":"a.example.test","port":22,"username":"u",
             "options":{"protocol":"ssh","auth":{"method":"password"},"connect_timeout_secs":10,"keepalive_interval_secs":0,"term":"xterm","scrollback_lines":10}},
            {"id":"6f1c1f7e-3e1d-4b0a-9c55-2b0e8f0e7a11","name":"bad","host":"bad host","port":22,"username":"u",
             "options":{"protocol":"ssh","auth":{"method":"password"},"connect_timeout_secs":10,"keepalive_interval_secs":0,"term":"xterm","scrollback_lines":10}},
            {"id":"6f1c1f7e-3e1d-4b0a-9c55-2b0e8f0e7a12","name":"unknown group","host":"b.example.test","port":3389,"username":"",
             "group_id":"6f1c1f7e-3e1d-4b0a-9c55-2b0e8f0e7aff",
             "options":{"protocol":"rdp","width":1024,"height":768,"domain":null,"security":"nla","connect_timeout_secs":10}}
        ]}"#;
        let plan = plan_import(
            json.as_bytes(),
            &HashSet::new(),
            &HashSet::new(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("import");
        assert_eq!(plan.profiles.len(), 2);
        assert_eq!(plan.profiles[1].group_id, None);
        assert_eq!(plan.rejected.len(), 1);
        assert_eq!(plan.rejected[0].index, 1);
    }

    #[test]
    fn other_formats_are_rejected() {
        let result = plan_import(
            br#"{"format":"someone-else.profiles","version":1,"profiles":[]}"#,
            &HashSet::new(),
            &HashSet::new(),
            OffsetDateTime::UNIX_EPOCH,
        );
        assert!(matches!(result, Err(ImportError::WrongFormat)));
    }

    #[test]
    fn malformed_files_are_rejected() {
        let none = HashSet::new();
        let groups = HashSet::new();
        let now = OffsetDateTime::UNIX_EPOCH;
        assert!(matches!(
            plan_import(b"{", &none, &groups, now),
            Err(ImportError::Malformed(_))
        ));
        assert!(matches!(
            plan_import(b"[]", &none, &groups, now),
            Err(ImportError::Malformed(_))
        ));
        assert_eq!(
            plan_import(br#"{"format":"other","version":1}"#, &none, &groups, now),
            Err(ImportError::WrongFormat)
        );
        assert_eq!(
            plan_import(
                br#"{"format":"pearl-solutions-remote-client.profiles","version":9}"#,
                &none,
                &groups,
                now
            ),
            Err(ImportError::UnsupportedVersion(9))
        );
        // Unknown fields (e.g. an attempt to smuggle a password) are refused.
        assert!(matches!(
            plan_import(
                br#"{"format":"pearl-solutions-remote-client.profiles","version":1,"password":"x"}"#,
                &none,
                &groups,
                now
            ),
            Err(ImportError::Malformed(_))
        ));
    }

    #[test]
    fn oversized_files_are_rejected() {
        let big = vec![b' '; MAX_IMPORT_BYTES + 1];
        assert_eq!(
            plan_import(&big, &HashSet::new(), &HashSet::new(), OffsetDateTime::UNIX_EPOCH),
            Err(ImportError::TooLarge)
        );
    }

    #[test]
    fn too_many_profiles_are_rejected() {
        let entry = r#"{"id":"6f1c1f7e-3e1d-4b0a-9c55-2b0e8f0e7a10","name":"n","host":"h","port":22,"username":"u","options":{"protocol":"ssh","auth":{"method":"password"},"connect_timeout_secs":10,"keepalive_interval_secs":0,"term":"xterm","scrollback_lines":1}}"#;
        let list = vec![entry; MAX_PROFILES + 1].join(",");
        let json = format!(
            r#"{{"format":"pearl-solutions-remote-client.profiles","version":1,"profiles":[{list}]}}"#
        );
        assert!(json.len() < MAX_IMPORT_BYTES);
        assert_eq!(
            plan_import(
                json.as_bytes(),
                &HashSet::new(),
                &HashSet::new(),
                OffsetDateTime::UNIX_EPOCH
            ),
            Err(ImportError::TooManyEntries)
        );
    }

    fn local(name: &str, shell: LocalShell) -> ConnectionProfile {
        let mut draft = ProfileDraft::new(domain::Protocol::Local);
        draft.name = name.into();
        draft.options = ConnectionOptions::Local(domain::LocalTerminalOptions {
            shell,
            ..domain::LocalTerminalOptions::default()
        });
        draft.into_new_profile(OffsetDateTime::UNIX_EPOCH).expect("valid")
    }

    /// Default, a custom command, WSL (in this order).
    pub(super) fn local_profiles() -> Vec<ConnectionProfile> {
        vec![
            local("default", LocalShell::Default),
            local(
                "custom",
                LocalShell::Program {
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), "echo imported".into()],
                },
            ),
            local(
                "wsl",
                LocalShell::Wsl {
                    distribution: "Ubuntu".into(),
                },
            ),
        ]
    }

    /// Checks the plan of an import of [`local_profiles`].
    pub(super) fn assert_custom_command_skipped(plan: &ImportPlan, profiles: &[ConnectionProfile]) {
        assert_eq!(plan.profiles.len(), 2);
        assert_eq!(plan.profiles[0].options, profiles[0].options);
        assert_eq!(plan.profiles[1].options, profiles[2].options);
        assert_eq!(plan.file_ids, vec![profiles[0].id, profiles[2].id]);
        assert_eq!(
            plan.rejected,
            vec![RejectedEntry {
                index: 1,
                reason: CUSTOM_COMMAND_SKIPPED.to_owned(),
            }]
        );
    }

    #[test]
    fn local_terminals_with_a_custom_command_are_not_imported() {
        let profiles = local_profiles();
        let json = export(&profiles, &[]).expect("export");
        // The export keeps the command: only the import refuses it.
        assert!(json.contains("echo imported"));
        let plan = plan_import(
            json.as_bytes(),
            &HashSet::new(),
            &HashSet::new(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("import");
        assert_custom_command_skipped(&plan, &profiles);
    }
}
