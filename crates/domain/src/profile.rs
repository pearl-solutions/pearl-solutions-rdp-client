//! Connection profiles, groups and their validation rules.
//!
//! Profiles never contain secrets. A profile only records *whether* a
//! password is stored in the operating system credential store; the
//! credential itself is addressed by the profile identifier.

use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::ids::{GroupId, ProfileId};

/// Maximum length of a profile or group name, in characters.
pub const MAX_NAME_CHARS: usize = 128;
/// Maximum length of a DNS host name (RFC 1035).
pub const MAX_HOST_CHARS: usize = 253;
/// Maximum length of a user name, in characters.
pub const MAX_USERNAME_CHARS: usize = 256;
/// Maximum length of a Windows domain name, in characters.
pub const MAX_DOMAIN_CHARS: usize = 255;
/// Maximum number of connections in a saved workspace.
pub const MAX_WORKSPACE_ENTRIES: usize = 64;
/// Maximum number of tags per profile.
pub const MAX_TAGS: usize = 32;
/// Maximum length of a tag, in characters.
pub const MAX_TAG_CHARS: usize = 64;
/// Maximum length of a private key path, in bytes.
pub const MAX_PATH_BYTES: usize = 4096;
/// Maximum length of the `TERM` value sent to an SSH server.
pub const MAX_TERM_CHARS: usize = 64;
/// Accepted range for connection timeouts, in seconds.
pub const TIMEOUT_RANGE_SECS: std::ops::RangeInclusive<u32> = 1..=300;
/// Accepted range for SSH keepalive intervals, in seconds (0 disables).
pub const KEEPALIVE_RANGE_SECS: std::ops::RangeInclusive<u32> = 0..=3600;
/// Accepted range for terminal scrollback, in lines.
pub const SCROLLBACK_RANGE: std::ops::RangeInclusive<u32> = 0..=100_000;
/// Accepted RDP desktop width range, in pixels.
pub const RDP_WIDTH_RANGE: std::ops::RangeInclusive<u32> = 640..=8192;
/// Accepted RDP desktop height range, in pixels.
pub const RDP_HEIGHT_RANGE: std::ops::RangeInclusive<u32> = 480..=8192;

/// Remote protocol of a profile or session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// Secure Shell interactive terminal.
    Ssh,
    /// Remote Desktop Protocol.
    Rdp,
}

impl Protocol {
    /// Default TCP port of the protocol.
    pub const fn default_port(self) -> u16 {
        match self {
            Protocol::Ssh => 22,
            Protocol::Rdp => 3389,
        }
    }

    /// Stable lowercase identifier, used in storage.
    pub const fn as_str(self) -> &'static str {
        match self {
            Protocol::Ssh => "ssh",
            Protocol::Rdp => "rdp",
        }
    }

    /// Parses the identifier produced by [`Protocol::as_str`].
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "ssh" => Some(Protocol::Ssh),
            "rdp" => Some(Protocol::Rdp),
            _ => None,
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Protocol::Ssh => "SSH",
            Protocol::Rdp => "RDP",
        })
    }
}

/// SSH authentication method.
///
/// SSH agent authentication is not offered in V1 (see `PLAN.md`, phase 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum SshAuthMethod {
    /// Password authentication. The password lives in the credential store
    /// or is asked for at connection time.
    Password,
    /// Public key authentication with an OpenSSH private key file. An
    /// optional passphrase lives in the credential store or is asked for.
    PublicKey {
        /// Path of the private key file on the local machine.
        key_path: PathBuf,
    },
}

/// SSH-specific options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshOptions {
    /// Authentication method.
    pub auth: SshAuthMethod,
    /// Timeout for DNS resolution, TCP connection and SSH handshake.
    pub connect_timeout_secs: u32,
    /// Keepalive interval in seconds; `0` disables keepalives.
    pub keepalive_interval_secs: u32,
    /// `TERM` value requested for the PTY.
    pub term: String,
    /// Number of scrollback lines kept by the terminal.
    pub scrollback_lines: u32,
}

impl Default for SshOptions {
    fn default() -> Self {
        Self {
            auth: SshAuthMethod::Password,
            connect_timeout_secs: 15,
            keepalive_interval_secs: 30,
            term: "xterm-256color".to_owned(),
            scrollback_lines: 10_000,
        }
    }
}

/// RDP transport security negotiation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RdpSecurityMode {
    /// Let client and server negotiate NLA or TLS. Legacy "RDP security"
    /// (no TLS) is never enabled.
    #[default]
    Negotiate,
    /// Require Network Level Authentication (CredSSP over TLS).
    Nla,
    /// Require TLS without NLA.
    Tls,
}

/// RDP-specific options.
///
/// The optional channels are set per profile (ADR 0012); new profiles have
/// them on (ADR 0017). Drive, printer, smart-card, serial and parallel port
/// redirection are not implemented and are always disabled by the engine.
/// The optional fields use `#[serde(default)]` so that options stored
/// before they existed still load (as "off").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RdpOptions {
    /// Desktop width in pixels.
    pub width: u32,
    /// Desktop height in pixels.
    pub height: u32,
    /// Optional Windows domain.
    pub domain: Option<String>,
    /// Security negotiation mode.
    pub security: RdpSecurityMode,
    /// Timeout for the whole connection sequence, in seconds.
    pub connect_timeout_secs: u32,
    /// Use the RDP graphics pipeline (MS-RDPEGFX) when the server offers it.
    #[serde(default)]
    pub graphics_pipeline: bool,
    /// Play the remote session's sound on this computer.
    #[serde(default)]
    pub audio: bool,
    /// Share plain text through the clipboard, in both directions.
    #[serde(default)]
    pub clipboard: bool,
    /// Copy and paste files through the clipboard, in both directions
    /// (ADR 0013). Requires `clipboard`.
    #[serde(default)]
    pub clipboard_files: bool,
}

/// Options of a new RDP profile. The graphics pipeline, audio playback and
/// the clipboard (text and files) are on (owner decision, ADR 0017); the
/// user can turn each off per profile. Options missing from a stored
/// profile (written before they existed) still load as off, so existing
/// profiles keep their behaviour.
impl Default for RdpOptions {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            domain: None,
            security: RdpSecurityMode::Negotiate,
            connect_timeout_secs: 30,
            graphics_pipeline: true,
            audio: true,
            clipboard: true,
            clipboard_files: true,
        }
    }
}

impl RdpOptions {
    /// Turns off the options that share local resources with the server
    /// (audio playback and clipboard). Used for profiles that were not
    /// configured in this application's editor, such as imported files.
    pub fn without_redirections(mut self) -> Self {
        self.audio = false;
        self.clipboard = false;
        self.clipboard_files = false;
        self
    }
}

/// Protocol-specific, typed and versioned connection options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "lowercase", deny_unknown_fields)]
pub enum ConnectionOptions {
    /// SSH options.
    Ssh(SshOptions),
    /// RDP options.
    Rdp(RdpOptions),
}

impl ConnectionOptions {
    /// Current schema version of the serialized options.
    pub const SCHEMA_VERSION: u32 = 1;

    /// Protocol described by these options.
    pub const fn protocol(&self) -> Protocol {
        match self {
            ConnectionOptions::Ssh(_) => Protocol::Ssh,
            ConnectionOptions::Rdp(_) => Protocol::Rdp,
        }
    }

    /// Default options for a protocol.
    pub fn default_for(protocol: Protocol) -> Self {
        match protocol {
            Protocol::Ssh => ConnectionOptions::Ssh(SshOptions::default()),
            Protocol::Rdp => ConnectionOptions::Rdp(RdpOptions::default()),
        }
    }
}

/// A group of profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionGroup {
    /// Identifier.
    pub id: GroupId,
    /// Display name.
    pub name: String,
}

impl ConnectionGroup {
    /// Validates the group name.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_name(&self.name)
    }
}

/// A validated, stored connection profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionProfile {
    /// Identifier.
    pub id: ProfileId,
    /// Display name.
    pub name: String,
    /// Host name or IP address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// User name (may be empty for RDP).
    pub username: String,
    /// Optional group.
    pub group_id: Option<GroupId>,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// Protocol options.
    pub options: ConnectionOptions,
    /// `true` when a secret for this profile is stored in the OS credential
    /// store. The secret itself is never part of the profile.
    pub has_saved_secret: bool,
    /// Creation time.
    pub created_at: OffsetDateTime,
    /// Last modification time.
    pub updated_at: OffsetDateTime,
    /// Last successful connection time.
    pub last_connected_at: Option<OffsetDateTime>,
}

impl ConnectionProfile {
    /// Protocol of the profile.
    pub const fn protocol(&self) -> Protocol {
        self.options.protocol()
    }

    /// Returns an editable draft of this profile.
    pub fn to_draft(&self) -> ProfileDraft {
        ProfileDraft {
            name: self.name.clone(),
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            group_id: self.group_id,
            tags: self.tags.clone(),
            options: self.options.clone(),
        }
    }

    /// Re-validates the profile (used after loading untrusted data).
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.to_draft().validate()
    }
}

/// Unvalidated user input for creating or editing a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDraft {
    /// Display name.
    pub name: String,
    /// Host name or IP address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// User name.
    pub username: String,
    /// Optional group.
    pub group_id: Option<GroupId>,
    /// Tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Protocol options.
    pub options: ConnectionOptions,
}

impl ProfileDraft {
    /// Creates an empty draft with defaults for `protocol`.
    pub fn new(protocol: Protocol) -> Self {
        Self {
            name: String::new(),
            host: String::new(),
            port: protocol.default_port(),
            username: String::new(),
            group_id: None,
            tags: Vec::new(),
            options: ConnectionOptions::default_for(protocol),
        }
    }

    /// Validates every field. Returns the first error found.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_name(&self.name)?;
        validate_host(&self.host)?;
        if self.port == 0 {
            return Err(ValidationError::InvalidPort);
        }
        validate_text(
            &self.username,
            MAX_USERNAME_CHARS,
            ValidationError::InvalidUsername,
        )?;
        if self.tags.len() > MAX_TAGS {
            return Err(ValidationError::TooManyTags);
        }
        for tag in &self.tags {
            if tag.trim().is_empty() {
                return Err(ValidationError::InvalidTag);
            }
            validate_text(tag, MAX_TAG_CHARS, ValidationError::InvalidTag)?;
        }
        match &self.options {
            ConnectionOptions::Ssh(ssh) => {
                if self.username.trim().is_empty() {
                    return Err(ValidationError::MissingUsername);
                }
                validate_ssh(ssh)
            }
            ConnectionOptions::Rdp(rdp) => validate_rdp(rdp),
        }
    }

    /// Validates the draft and builds a new profile.
    pub fn into_new_profile(self, now: OffsetDateTime) -> Result<ConnectionProfile, ValidationError> {
        self.validate()?;
        Ok(ConnectionProfile {
            id: ProfileId::new(),
            name: self.name.trim().to_owned(),
            host: self.host.trim().to_owned(),
            port: self.port,
            username: self.username,
            group_id: self.group_id,
            tags: self.tags,
            options: self.options,
            has_saved_secret: false,
            created_at: now,
            updated_at: now,
            last_connected_at: None,
        })
    }

    /// Validates the draft and applies it to an existing profile.
    pub fn apply_to(
        self,
        profile: &mut ConnectionProfile,
        now: OffsetDateTime,
    ) -> Result<(), ValidationError> {
        self.validate()?;
        profile.name = self.name.trim().to_owned();
        profile.host = self.host.trim().to_owned();
        profile.port = self.port;
        profile.username = self.username;
        profile.group_id = self.group_id;
        profile.tags = self.tags;
        profile.options = self.options;
        profile.updated_at = now;
        Ok(())
    }
}

/// A profile validation failure. Messages are safe to display: they never
/// contain the rejected value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    /// Name empty, too long or containing control characters.
    #[error("the name must contain 1 to {MAX_NAME_CHARS} printable characters")]
    InvalidName,
    /// Host empty, too long or not a valid host name / IP address.
    #[error("the host must be a valid host name or IP address")]
    InvalidHost,
    /// Port 0.
    #[error("the port must be between 1 and 65535")]
    InvalidPort,
    /// User name too long or containing control characters.
    #[error("the user name is too long or contains control characters")]
    InvalidUsername,
    /// SSH requires a user name.
    #[error("a user name is required for SSH")]
    MissingUsername,
    /// Too many tags.
    #[error("a profile can have at most {MAX_TAGS} tags")]
    TooManyTags,
    /// Invalid tag.
    #[error("tags must contain 1 to {MAX_TAG_CHARS} printable characters")]
    InvalidTag,
    /// Invalid private key path.
    #[error("the private key path is empty, too long or invalid")]
    InvalidKeyPath,
    /// Invalid `TERM` value.
    #[error("the terminal type must contain 1 to {MAX_TERM_CHARS} ASCII letters, digits, '-' or '.'")]
    InvalidTerm,
    /// Timeout out of range.
    #[error("the timeout must be between 1 and 300 seconds")]
    InvalidTimeout,
    /// Keepalive out of range.
    #[error("the keepalive interval must be between 0 and 3600 seconds")]
    InvalidKeepalive,
    /// Scrollback out of range.
    #[error("the scrollback must be between 0 and 100000 lines")]
    InvalidScrollback,
    /// RDP resolution out of range.
    #[error("the RDP resolution must be between 640x480 and 8192x8192")]
    InvalidResolution,
    /// Invalid Windows domain.
    #[error("the domain is too long or contains invalid characters")]
    InvalidDomain,
    /// File copy-paste needs the clipboard to be shared.
    #[error("copying files through the clipboard requires clipboard sharing")]
    FilesWithoutClipboard,
    /// A saved workspace without connections.
    #[error("a workspace needs at least one connection")]
    EmptyWorkspace,
    /// A saved workspace with too many connections.
    #[error("a workspace can have at most {MAX_WORKSPACE_ENTRIES} connections")]
    TooManyWorkspaceEntries,
    /// A saved workspace listing a connection twice.
    #[error("a workspace lists each connection at most once")]
    DuplicateWorkspaceEntry,
}

fn has_control_chars(value: &str) -> bool {
    value.chars().any(char::is_control)
}

fn validate_text(value: &str, max_chars: usize, error: ValidationError) -> Result<(), ValidationError> {
    if value.chars().count() > max_chars || has_control_chars(value) {
        return Err(error);
    }
    Ok(())
}

pub(crate) fn validate_name(name: &str) -> Result<(), ValidationError> {
    if name.trim().is_empty() {
        return Err(ValidationError::InvalidName);
    }
    validate_text(name, MAX_NAME_CHARS, ValidationError::InvalidName)
}

/// Validates a host name (RFC 1123 labels) or an IPv4/IPv6 literal.
pub fn validate_host(host: &str) -> Result<(), ValidationError> {
    let host = host.trim();
    if host.is_empty() || host.len() > MAX_HOST_CHARS {
        return Err(ValidationError::InvalidHost);
    }
    if host.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() {
        return Err(ValidationError::InvalidHost);
    }
    for label in host.split('.') {
        let valid = !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !valid {
            return Err(ValidationError::InvalidHost);
        }
    }
    Ok(())
}

fn validate_ssh(ssh: &SshOptions) -> Result<(), ValidationError> {
    if let SshAuthMethod::PublicKey { key_path } = &ssh.auth {
        let Some(path) = key_path.to_str() else {
            return Err(ValidationError::InvalidKeyPath);
        };
        if path.trim().is_empty() || path.len() > MAX_PATH_BYTES || has_control_chars(path) {
            return Err(ValidationError::InvalidKeyPath);
        }
    }
    if !TIMEOUT_RANGE_SECS.contains(&ssh.connect_timeout_secs) {
        return Err(ValidationError::InvalidTimeout);
    }
    if !KEEPALIVE_RANGE_SECS.contains(&ssh.keepalive_interval_secs) {
        return Err(ValidationError::InvalidKeepalive);
    }
    if !SCROLLBACK_RANGE.contains(&ssh.scrollback_lines) {
        return Err(ValidationError::InvalidScrollback);
    }
    let term_ok = !ssh.term.is_empty()
        && ssh.term.len() <= MAX_TERM_CHARS
        && ssh
            .term
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if !term_ok {
        return Err(ValidationError::InvalidTerm);
    }
    Ok(())
}

fn validate_rdp(rdp: &RdpOptions) -> Result<(), ValidationError> {
    if !RDP_WIDTH_RANGE.contains(&rdp.width) || !RDP_HEIGHT_RANGE.contains(&rdp.height) {
        return Err(ValidationError::InvalidResolution);
    }
    if !TIMEOUT_RANGE_SECS.contains(&rdp.connect_timeout_secs) {
        return Err(ValidationError::InvalidTimeout);
    }
    if let Some(domain) = &rdp.domain {
        let valid = domain.chars().count() <= MAX_DOMAIN_CHARS
            && !has_control_chars(domain)
            && !domain.contains(['\\', '/', '@']);
        if !valid {
            return Err(ValidationError::InvalidDomain);
        }
    }
    if rdp.clipboard_files && !rdp.clipboard {
        return Err(ValidationError::FilesWithoutClipboard);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh_draft() -> ProfileDraft {
        ProfileDraft {
            name: "Build server".into(),
            host: "build.example.test".into(),
            port: 22,
            username: "alice".into(),
            group_id: None,
            tags: vec!["lab".into()],
            options: ConnectionOptions::Ssh(SshOptions::default()),
        }
    }

    fn rdp_draft() -> ProfileDraft {
        ProfileDraft {
            name: "Desktop".into(),
            host: "192.0.2.10".into(),
            port: 3389,
            username: String::new(),
            group_id: None,
            tags: vec![],
            options: ConnectionOptions::Rdp(RdpOptions::default()),
        }
    }

    #[test]
    fn valid_drafts_pass() {
        assert_eq!(ssh_draft().validate(), Ok(()));
        assert_eq!(rdp_draft().validate(), Ok(()));
    }

    #[test]
    fn hosts_are_validated() {
        for ok in [
            "a",
            "host-1.example.test",
            "10.0.0.1",
            "::1",
            "fe80::1",
            "srv_1.lan",
            "example.test.",
        ] {
            assert_eq!(validate_host(ok), Ok(()), "{ok}");
        }
        let long_label = "a".repeat(64);
        let too_long = format!("{}.test", "a.".repeat(130));
        for bad in [
            "",
            " ",
            "-bad.example",
            "bad-.example",
            "a..b",
            "host name",
            "host\nname",
            "user@host",
            "host:22",
            ".",
            long_label.as_str(),
            too_long.as_str(),
        ] {
            assert_eq!(validate_host(bad), Err(ValidationError::InvalidHost), "{bad:?}");
        }
    }

    #[test]
    fn name_rules() {
        let mut d = ssh_draft();
        d.name = "  ".into();
        assert_eq!(d.validate(), Err(ValidationError::InvalidName));
        d.name = "x".repeat(MAX_NAME_CHARS + 1);
        assert_eq!(d.validate(), Err(ValidationError::InvalidName));
        d.name = "bad\u{7}".into();
        assert_eq!(d.validate(), Err(ValidationError::InvalidName));
    }

    #[test]
    fn port_zero_is_rejected() {
        let mut d = ssh_draft();
        d.port = 0;
        assert_eq!(d.validate(), Err(ValidationError::InvalidPort));
    }

    #[test]
    fn ssh_requires_username() {
        let mut d = ssh_draft();
        d.username = String::new();
        assert_eq!(d.validate(), Err(ValidationError::MissingUsername));
        let mut r = rdp_draft();
        r.username = String::new();
        assert_eq!(r.validate(), Ok(()));
    }

    #[test]
    fn ssh_option_ranges() {
        let mut d = ssh_draft();
        if let ConnectionOptions::Ssh(o) = &mut d.options {
            o.connect_timeout_secs = 0;
        }
        assert_eq!(d.validate(), Err(ValidationError::InvalidTimeout));

        let mut d = ssh_draft();
        if let ConnectionOptions::Ssh(o) = &mut d.options {
            o.term = "xterm; rm -rf".into();
        }
        assert_eq!(d.validate(), Err(ValidationError::InvalidTerm));

        let mut d = ssh_draft();
        if let ConnectionOptions::Ssh(o) = &mut d.options {
            o.auth = SshAuthMethod::PublicKey {
                key_path: PathBuf::new(),
            };
        }
        assert_eq!(d.validate(), Err(ValidationError::InvalidKeyPath));

        let mut d = ssh_draft();
        if let ConnectionOptions::Ssh(o) = &mut d.options {
            o.scrollback_lines = 100_001;
        }
        assert_eq!(d.validate(), Err(ValidationError::InvalidScrollback));
    }

    #[test]
    fn rdp_option_ranges() {
        let mut d = rdp_draft();
        if let ConnectionOptions::Rdp(o) = &mut d.options {
            o.width = 100;
        }
        assert_eq!(d.validate(), Err(ValidationError::InvalidResolution));

        let mut d = rdp_draft();
        if let ConnectionOptions::Rdp(o) = &mut d.options {
            o.domain = Some("CORP\\evil".into());
        }
        assert_eq!(d.validate(), Err(ValidationError::InvalidDomain));
    }

    #[test]
    fn tags_are_bounded() {
        let mut d = ssh_draft();
        d.tags = vec!["t".into(); MAX_TAGS + 1];
        assert_eq!(d.validate(), Err(ValidationError::TooManyTags));
        d.tags = vec![" ".into()];
        assert_eq!(d.validate(), Err(ValidationError::InvalidTag));
    }

    #[test]
    fn draft_round_trips_through_profile() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let profile = ssh_draft().into_new_profile(now).expect("valid");
        assert_eq!(profile.to_draft(), ssh_draft());
        assert_eq!(profile.protocol(), Protocol::Ssh);
        assert!(!profile.has_saved_secret);
    }

    #[test]
    fn apply_updates_timestamp() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let mut profile = ssh_draft().into_new_profile(now).expect("valid");
        let later = now + time::Duration::hours(1);
        let mut draft = profile.to_draft();
        draft.name = "Renamed".into();
        draft.apply_to(&mut profile, later).expect("valid");
        assert_eq!(profile.name, "Renamed");
        assert_eq!(profile.updated_at, later);
        assert_eq!(profile.created_at, now);
    }

    #[test]
    fn options_json_is_tagged_and_strict() {
        let json = serde_json_like(&ConnectionOptions::Ssh(SshOptions::default()));
        assert!(json.contains("\"protocol\":\"ssh\""));
        let unknown = r#"{"protocol":"rdp","width":1280,"height":800,"domain":null,"security":"negotiate","connect_timeout_secs":30,"ignore_certificate":true}"#;
        assert!(serde_json::from_str::<ConnectionOptions>(unknown).is_err());
    }

    #[test]
    fn rdp_options_stored_before_redirections_still_load() {
        // Exact shape written by earlier versions (no opt-in fields).
        let old = r#"{"protocol":"rdp","width":1024,"height":768,"domain":"CORP","security":"nla","connect_timeout_secs":20}"#;
        let options: ConnectionOptions = serde_json::from_str(old).expect("old options load");
        let ConnectionOptions::Rdp(rdp) = options else {
            panic!("rdp options expected");
        };
        assert_eq!((rdp.width, rdp.height), (1024, 768));
        assert_eq!(rdp.security, RdpSecurityMode::Nla);
        assert!(!rdp.graphics_pipeline);
        assert!(!rdp.audio);
        assert!(!rdp.clipboard);
        assert!(!rdp.clipboard_files);
    }

    #[test]
    fn rdp_options_with_text_clipboard_only_still_load() {
        // Shape written before file copy-paste existed.
        let old = r#"{"protocol":"rdp","width":1024,"height":768,"domain":null,"security":"negotiate","connect_timeout_secs":30,"graphics_pipeline":true,"audio":false,"clipboard":true}"#;
        let options: ConnectionOptions = serde_json::from_str(old).expect("old options load");
        let ConnectionOptions::Rdp(rdp) = options else {
            panic!("rdp options expected");
        };
        assert!(rdp.clipboard);
        assert!(!rdp.clipboard_files);
    }

    #[test]
    fn file_copy_requires_the_clipboard() {
        let mut draft = ProfileDraft::new(Protocol::Rdp);
        draft.name = "Desktop".into();
        draft.host = "desktop.example.test".into();
        let ConnectionOptions::Rdp(rdp) = &mut draft.options else {
            panic!("rdp options expected");
        };
        rdp.clipboard = false;
        rdp.clipboard_files = true;
        assert_eq!(draft.validate(), Err(ValidationError::FilesWithoutClipboard));
        if let ConnectionOptions::Rdp(rdp) = &mut draft.options {
            rdp.clipboard = true;
        }
        assert_eq!(draft.validate(), Ok(()));
    }

    #[test]
    fn rdp_opt_in_options_round_trip() {
        let options = ConnectionOptions::Rdp(RdpOptions {
            graphics_pipeline: true,
            audio: true,
            clipboard: true,
            clipboard_files: true,
            ..RdpOptions::default()
        });
        let json = serde_json_like(&options);
        assert!(json.contains("\"graphics_pipeline\":true"));
        assert!(json.contains("\"audio\":true"));
        assert!(json.contains("\"clipboard\":true"));
        assert!(json.contains("\"clipboard_files\":true"));
        let back: ConnectionOptions = serde_json::from_str(&json).expect("round trip");
        assert_eq!(back, options);
    }

    #[test]
    fn new_rdp_profiles_share_clipboard_audio_and_graphics() {
        let rdp = RdpOptions::default();
        assert!(rdp.graphics_pipeline && rdp.audio && rdp.clipboard && rdp.clipboard_files);
        let ConnectionOptions::Rdp(rdp) = ProfileDraft::new(Protocol::Rdp).options else {
            panic!("rdp options expected");
        };
        assert!(rdp.graphics_pipeline && rdp.audio && rdp.clipboard && rdp.clipboard_files);
    }

    #[test]
    fn without_redirections_keeps_graphics_settings() {
        let rdp = RdpOptions {
            graphics_pipeline: true,
            audio: true,
            clipboard: true,
            clipboard_files: true,
            ..RdpOptions::default()
        }
        .without_redirections();
        assert!(rdp.graphics_pipeline);
        assert!(!rdp.audio);
        assert!(!rdp.clipboard);
        assert!(!rdp.clipboard_files);
    }

    fn serde_json_like(options: &ConnectionOptions) -> String {
        serde_json::to_string(options).expect("serializable")
    }

    #[test]
    fn protocol_ids_round_trip() {
        for p in [Protocol::Ssh, Protocol::Rdp] {
            assert_eq!(Protocol::parse(p.as_str()), Some(p));
        }
        assert_eq!(Protocol::parse("vnc"), None);
    }
}
