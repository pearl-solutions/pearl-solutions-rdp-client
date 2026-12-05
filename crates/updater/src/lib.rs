//! Updates from GitHub Releases (ADR 0018).
//!
//! * [`Updater::latest_release`] asks the GitHub API for the latest
//!   published release and keeps it only when its tag is a newer version.
//! * [`Updater::download`] fetches the archive of this platform and
//!   `SHA256SUMS.txt` from the release, and checks the archive's SHA-256.
//! * [`archive::extract`] unpacks it into a staging folder, refusing unsafe
//!   entries; [`install`] replaces the running copy and restarts it.
//!
//! Everything received from the network is untrusted: sizes are capped and
//! only the fields needed are read.

pub mod archive;
mod client;
pub mod install;

use std::fmt;

pub use client::{Endpoints, Updater};
pub use semver::Version;

/// GitHub repository the releases are published in (`owner/name`).
pub const REPOSITORY: &str = "pearl-solutions/pearl-solutions-rdp-client";

/// Product name used in archive names and the User-Agent.
pub const PRODUCT: &str = "pearl-solutions-remote-client";

/// Name of the checksum file of a release.
pub const SUMS_FILE: &str = "SHA256SUMS.txt";

/// Largest accepted GitHub API answer.
pub const MAX_API_BYTES: u64 = 1024 * 1024;
/// Largest accepted checksum file.
pub const MAX_SUMS_BYTES: u64 = 64 * 1024;
/// Largest accepted archive.
pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// A release newer than the running version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Version (the tag without its `v`).
    pub version: Version,
    /// Tag, `v` + version.
    pub tag: String,
    /// Release page on GitHub.
    pub page_url: String,
}

/// Update errors. Messages are shown to the user and contain no secrets.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// Network or HTTP error.
    #[error("cannot reach GitHub: {0}")]
    Network(String),
    /// Unexpected HTTP status.
    #[error("GitHub answered with HTTP status {0}")]
    Status(u16),
    /// An answer is larger than allowed.
    #[error("the {0} is larger than allowed")]
    TooLarge(&'static str),
    /// An answer could not be understood.
    #[error("unexpected answer from GitHub: {0}")]
    Malformed(&'static str),
    /// No build of this release for this platform.
    #[error("this release has no build for this platform ({0})")]
    NoAsset(String),
    /// The downloaded archive does not match its checksum.
    #[error("the downloaded archive does not match its SHA-256 checksum")]
    Checksum,
    /// The archive contains an entry that is not allowed.
    #[error("the archive contains an unsafe or unexpected entry: {0}")]
    UnsafeArchive(String),
    /// This copy cannot update itself (development build, unknown layout).
    #[error(
        "this copy of the application cannot update itself; download the new version from the release page"
    )]
    Unsupported,
    /// File system error while installing.
    #[error("cannot install the update: {0}")]
    Io(String),
}

impl From<std::io::Error> for UpdateError {
    fn from(err: std::io::Error) -> Self {
        UpdateError::Io(err.to_string())
    }
}

/// Operating system and archive format of a published build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Platform {
    /// `windows`, `linux` or `macos`.
    pub os: &'static str,
    /// Architecture as written in archive names (`x86_64`, `arm64`...).
    pub arch: &'static str,
}

impl Platform {
    /// The platform this program was built for, when releases can exist
    /// for it.
    pub fn current() -> Option<Self> {
        let os = match std::env::consts::OS {
            "windows" => "windows",
            "linux" => "linux",
            "macos" => "macos",
            _ => return None,
        };
        // Same names as the packaging scripts: macOS uses `uname -m`
        // (arm64), Windows and Linux `x86_64` / `aarch64`.
        let arch = match (os, std::env::consts::ARCH) {
            ("macos", "aarch64") => "arm64",
            (_, "x86_64") => "x86_64",
            (_, "aarch64") => "aarch64",
            _ => return None,
        };
        Some(Self { os, arch })
    }

    /// Archive extension of this platform.
    pub fn extension(self) -> &'static str {
        if self.os == "linux" { "tar.gz" } else { "zip" }
    }

    /// Archive name of `version` for this platform (ADR 0015).
    pub fn asset_name(self, version: &Version) -> String {
        format!(
            "{PRODUCT}-{version}-{}-{}.{}",
            self.os,
            self.arch,
            self.extension()
        )
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.os, self.arch)
    }
}

#[derive(serde::Deserialize)]
struct LatestRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// Reads the GitHub "latest release" answer. Returns the release when it is
/// newer than `current`.
pub fn parse_latest_release(
    json: &[u8],
    repository: &str,
    current: &Version,
) -> Result<Option<Release>, UpdateError> {
    let latest: LatestRelease =
        serde_json::from_slice(json).map_err(|_| UpdateError::Malformed("release information"))?;
    if latest.draft || latest.prerelease {
        return Ok(None);
    }
    let version = latest
        .tag_name
        .strip_prefix('v')
        .and_then(|v| Version::parse(v).ok())
        .filter(|v| v.build.is_empty())
        .ok_or(UpdateError::Malformed("release tag"))?;
    // Only a link to this repository's release pages is ever opened.
    let page_prefix = format!("https://github.com/{repository}/releases/");
    let page_url = if latest.html_url.starts_with(&page_prefix)
        && latest.html_url.len() < 512
        && !latest.html_url.contains(char::is_whitespace)
    {
        latest.html_url
    } else {
        format!("https://github.com/{repository}/releases/tag/v{version}")
    };
    if version <= *current {
        return Ok(None);
    }
    Ok(Some(Release {
        tag: format!("v{version}"),
        version,
        page_url,
    }))
}

/// Finds the SHA-256 of `name` in a `sha256sum` file (`<hex>  <name>` or
/// `<hex> *<name>` lines).
pub fn checksum_for(sums: &str, name: &str) -> Result<[u8; 32], UpdateError> {
    for line in sums.lines() {
        let Some((hex, file)) = line.trim_end().split_once(char::is_whitespace) else {
            continue;
        };
        let file = file.trim_start().trim_start_matches('*');
        if file != name {
            continue;
        }
        return parse_hex(hex).ok_or(UpdateError::Malformed("checksum file"));
    }
    Err(UpdateError::NoAsset(name.to_owned()))
}

fn parse_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).expect("version")
    }

    fn answer(tag: &str) -> String {
        format!(
            r#"{{"tag_name":"{tag}","html_url":"https://github.com/{REPOSITORY}/releases/tag/{tag}","draft":false,"prerelease":false,"body":"ignored"}}"#
        )
    }

    #[test]
    fn newer_releases_only() {
        let current = v("1.0.1");
        let release = parse_latest_release(answer("v1.0.2").as_bytes(), REPOSITORY, &current)
            .expect("parse")
            .expect("newer");
        assert_eq!(release.version, v("1.0.2"));
        assert_eq!(release.tag, "v1.0.2");
        assert!(release.page_url.ends_with("/releases/tag/v1.0.2"));
        for same_or_older in ["v1.0.1", "v1.0.0", "v0.9.9"] {
            assert_eq!(
                parse_latest_release(answer(same_or_older).as_bytes(), REPOSITORY, &current).expect("parse"),
                None
            );
        }
        // A final release is newer than a pre-release of the same version.
        assert!(
            parse_latest_release(answer("v1.1.0").as_bytes(), REPOSITORY, &v("1.1.0-rc.1"))
                .expect("parse")
                .is_some()
        );
    }

    #[test]
    fn malformed_answers_are_rejected() {
        let current = v("1.0.0");
        for json in [
            "",
            "not json",
            "{}",
            r#"{"tag_name":"1.2.0","html_url":"x"}"#,
            r#"{"tag_name":"vlatest","html_url":"x"}"#,
            r#"{"tag_name":"v1.2","html_url":"x"}"#,
            r#"{"tag_name":"v1.2.0+build","html_url":"x"}"#,
            r#"{"tag_name":42,"html_url":"x"}"#,
        ] {
            assert!(
                parse_latest_release(json.as_bytes(), REPOSITORY, &current).is_err(),
                "{json}"
            );
        }
        // Drafts and pre-releases are never offered.
        let draft = r#"{"tag_name":"v9.0.0","html_url":"x","draft":true}"#;
        assert_eq!(
            parse_latest_release(draft.as_bytes(), REPOSITORY, &current).expect("parse"),
            None
        );
        let pre = r#"{"tag_name":"v9.0.0","html_url":"x","prerelease":true}"#;
        assert_eq!(
            parse_latest_release(pre.as_bytes(), REPOSITORY, &current).expect("parse"),
            None
        );
    }

    #[test]
    fn foreign_release_links_are_replaced() {
        let json = r#"{"tag_name":"v2.0.0","html_url":"https://evil.example.test/x"}"#;
        let release = parse_latest_release(json.as_bytes(), REPOSITORY, &v("1.0.0"))
            .expect("parse")
            .expect("newer");
        assert_eq!(
            release.page_url,
            format!("https://github.com/{REPOSITORY}/releases/tag/v2.0.0")
        );
    }

    #[test]
    fn asset_names_follow_the_packaging_scripts() {
        let version = v("1.2.3");
        let windows = Platform {
            os: "windows",
            arch: "x86_64",
        };
        let linux = Platform {
            os: "linux",
            arch: "x86_64",
        };
        let macos = Platform {
            os: "macos",
            arch: "arm64",
        };
        assert_eq!(
            windows.asset_name(&version),
            "pearl-solutions-remote-client-1.2.3-windows-x86_64.zip"
        );
        assert_eq!(
            linux.asset_name(&version),
            "pearl-solutions-remote-client-1.2.3-linux-x86_64.tar.gz"
        );
        assert_eq!(
            macos.asset_name(&version),
            "pearl-solutions-remote-client-1.2.3-macos-arm64.zip"
        );
        assert!(Platform::current().is_some());
    }

    #[test]
    fn checksums_are_read_from_sha256sum_files() {
        let hex = "ab".repeat(32);
        let sums = format!(
            "{}  other.zip\n{hex}  wanted.zip\n{} *starred.tar.gz\r\n",
            "00".repeat(32),
            "11".repeat(32)
        );
        assert_eq!(checksum_for(&sums, "wanted.zip").expect("sum"), [0xab; 32]);
        assert_eq!(checksum_for(&sums, "starred.tar.gz").expect("sum"), [0x11; 32]);
        assert!(matches!(
            checksum_for(&sums, "missing.zip"),
            Err(UpdateError::NoAsset(_))
        ));
        for bad in [
            "zz  wanted.zip",
            "abcd  wanted.zip",
            &format!("{}g  wanted.zip", "a".repeat(63)),
        ] {
            assert!(
                matches!(checksum_for(bad, "wanted.zip"), Err(UpdateError::Malformed(_))),
                "{bad}"
            );
        }
    }
}
