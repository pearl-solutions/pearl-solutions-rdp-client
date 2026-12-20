//! Updates from GitHub Releases (ADR 0018).
//!
//! * [`Updater::latest_release`] asks the GitHub API for the latest
//!   published release and keeps it only when its tag is a newer version,
//!   with the notes of the releases up to it ([`parse_release_notes`]).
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
/// Largest accepted list of releases (the notes of an update).
pub const MAX_LIST_BYTES: u64 = 4 * 1024 * 1024;
/// Releases listed when gathering the notes of an update.
// shortcut: notes of releases older than the 20 latest are not shown; page
// through the list if users skip more versions than that.
pub const NOTES_RELEASES: u8 = 20;
/// Largest text kept from the notes, all releases together.
pub const MAX_NOTES_BYTES: usize = 16 * 1024;
/// Most lines kept from the notes, all releases together.
pub const MAX_NOTES_LINES: usize = 200;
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
    /// Notes of the releases newer than the running version up to this
    /// one, newest first. Empty when they could not be fetched.
    pub notes: Vec<ReleaseNotes>,
}

/// Notes of one release, as bounded plain text (see [`parse_release_notes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseNotes {
    /// Version of the release.
    pub version: Version,
    /// Lines of plain text, separated by `\n`.
    pub text: String,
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
    /// macOS runs this copy from a read-only place (App Translocation).
    #[error(
        "macOS runs this copy from a read-only location because it was opened where it was unzipped; move the application with the Finder (for example to Applications), open it again, then update"
    )]
    Translocated,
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
        Self::for_target(std::env::consts::OS, std::env::consts::ARCH)
    }

    /// The platform of a build for `os` and `arch` (values of
    /// `std::env::consts`). The architecture is part of the archive name,
    /// so an `x86_64` build only ever installs `x86_64` archives and an
    /// `aarch64` build only `aarch64` ones (`arm64` on macOS).
    pub fn for_target(os: &str, arch: &str) -> Option<Self> {
        let os = match os {
            "windows" => "windows",
            "linux" => "linux",
            "macos" => "macos",
            _ => return None,
        };
        // Same names as the packaging scripts: macOS uses `uname -m`
        // (arm64), Windows and Linux `x86_64` / `aarch64`.
        let arch = match (os, arch) {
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
    let version = tag_version(&latest.tag_name).ok_or(UpdateError::Malformed("release tag"))?;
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
        notes: Vec::new(),
    }))
}

/// Version of a `v<semver>` tag without build metadata.
fn tag_version(tag: &str) -> Option<Version> {
    tag.strip_prefix('v')
        .and_then(|v| Version::parse(v).ok())
        .filter(|v| v.build.is_empty())
}

#[derive(serde::Deserialize)]
struct ListedRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
}

/// Reads the GitHub list of releases and returns the notes of the published
/// releases newer than `current` and not newer than `offered`, newest
/// first. The notes are untrusted: they are turned into plain text and
/// capped at [`MAX_NOTES_BYTES`] and [`MAX_NOTES_LINES`] in all.
pub fn parse_release_notes(
    json: &[u8],
    current: &Version,
    offered: &Version,
) -> Result<Vec<ReleaseNotes>, UpdateError> {
    let listed: Vec<ListedRelease> =
        serde_json::from_slice(json).map_err(|_| UpdateError::Malformed("release list"))?;
    let mut releases: Vec<(Version, String)> = listed
        .into_iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| Some((tag_version(&release.tag_name)?, release.body.unwrap_or_default())))
        .filter(|(version, _)| version.pre.is_empty() && version > current && version <= offered)
        .collect();
    releases.sort_by(|a, b| b.0.cmp(&a.0));
    releases.dedup_by(|a, b| a.0 == b.0);
    let (mut bytes, mut lines) = (MAX_NOTES_BYTES, MAX_NOTES_LINES);
    let mut notes: Vec<ReleaseNotes> = Vec::new();
    for (version, body) in releases {
        if bytes == 0 || lines == 0 {
            // Older releases left out: say so, unless the last note is cut.
            if let Some(last) = notes.last_mut().filter(|n| !n.text.ends_with('…')) {
                last.text.push_str("\n…");
            }
            break;
        }
        let text = plain_text(&body, &mut bytes, &mut lines);
        notes.push(ReleaseNotes { version, text });
    }
    Ok(notes)
}

/// Markdown notes as plain text lines, within the remaining `bytes` and
/// `lines`; a cut is marked with `…`.
fn plain_text(markdown: &str, bytes: &mut usize, lines: &mut usize) -> String {
    let mut kept = Vec::new();
    for line in markdown.lines().filter_map(plain_line) {
        if *bytes == 0 || *lines == 0 {
            kept.push("…".to_owned());
            break;
        }
        *lines -= 1;
        if line.len() >= *bytes {
            let mut cut = *bytes;
            while !line.is_char_boundary(cut) {
                cut -= 1;
            }
            kept.push(format!("{}…", &line[..cut]));
            *bytes = 0;
            break;
        }
        *bytes -= line.len() + 1;
        kept.push(line);
    }
    kept.join("\n")
}

/// One Markdown line as plain text: no control or invisible formatting
/// characters, no heading, bold or code markers; `*` and `+` bullets become
/// `- `. `None` for blank lines, rules and HTML comments.
fn plain_line(raw: &str) -> Option<String> {
    let line: String = raw
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .filter(|&c| !c.is_control() && !is_invisible(c))
        .collect();
    let line = line.replace("**", "").replace('`', "");
    let mut line = line.trim();
    if let Some(rest) = line.trim_start_matches('#').strip_prefix(' ') {
        line = rest.trim_start();
    }
    // Blank lines and rules (`---`, `***`) carry nothing.
    if line.chars().all(|c| matches!(c, '-' | '*' | '_' | '=')) || line.starts_with("<!--") {
        return None;
    }
    Some(
        match line.strip_prefix("* ").or_else(|| line.strip_prefix("+ ")) {
            Some(item) => format!("- {item}"),
            None => line.to_owned(),
        },
    )
}

/// Zero-width, bidirectional, soft-hyphen, tag and line-separator
/// characters: they could hide or reorder text.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}'
    )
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

    fn listed(tag: &str, body: &str, extra: &str) -> serde_json::Value {
        let mut release =
            serde_json::json!({"tag_name": tag, "body": body, "draft": false, "prerelease": false});
        if !extra.is_empty() {
            release[extra] = serde_json::Value::Bool(true);
        }
        release
    }

    fn notes(list: &[serde_json::Value], current: &str, offered: &str) -> Vec<ReleaseNotes> {
        let json = serde_json::to_vec(list).expect("json");
        parse_release_notes(&json, &v(current), &v(offered)).expect("parse")
    }

    #[test]
    fn notes_cover_the_skipped_versions_newest_first() {
        let list = [
            listed("v1.8.0", "after the offer", ""),
            listed("v1.4.0", "four", ""),
            listed("v1.7.0", "seven", ""),
            listed("v1.3.0", "running", ""),
            listed("v1.2.0", "older", ""),
            listed("v1.6.0", "draft", "draft"),
            listed("v1.6.0-rc.1", "flagged pre-release", "prerelease"),
            listed("v1.5.0-rc.1", "pre-release by its version", ""),
            listed("latest", "unparseable", ""),
            listed("v1.5.0+build", "build metadata", ""),
            listed("v1.5.0", "five", ""),
            listed("v1.5.0", "duplicate", ""),
        ];
        let notes = notes(&list, "1.3.0", "1.7.0");
        let seen: Vec<_> = notes
            .iter()
            .map(|n| (n.version.to_string(), n.text.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("1.7.0".to_owned(), "seven"),
                ("1.5.0".to_owned(), "five"),
                ("1.4.0".to_owned(), "four")
            ]
        );
        // A null body is an empty one; nothing newer is none.
        let null = serde_json::json!([{"tag_name": "v1.4.0", "body": null}]);
        let json = serde_json::to_vec(&null).expect("json");
        assert_eq!(
            parse_release_notes(&json, &v("1.3.0"), &v("1.4.0")).expect("parse")[0].text,
            ""
        );
        assert!(notes_for_one("v1.3.0", "x", "1.3.0").is_empty());
        assert!(parse_release_notes(b"{}", &v("1.0.0"), &v("2.0.0")).is_err());
    }

    fn notes_for_one(tag: &str, body: &str, current: &str) -> Vec<ReleaseNotes> {
        notes(&[listed(tag, body, "")], current, "9.0.0")
    }

    #[test]
    fn notes_become_plain_text() {
        let body = "## Features\r\n\r\n* **ui:** move with `Tab`\n+ second\n  - nested\n---\n\
                    <!-- generated -->\n#42 stays\n\u{1b}[31mred\u{7}\tdone\u{202e}txt\u{200b}\u{61c}\u{ad}\u{e0041}\n\
                    [link](https://example.test/x)";
        let text = &notes_for_one("v2.0.0", body, "1.0.0")[0].text;
        assert_eq!(
            text,
            "Features\n- ui: move with Tab\n- second\n- nested\n#42 stays\n[31mred donetxt\n\
             [link](https://example.test/x)"
        );
        assert!(!text.chars().any(|c| c.is_control() && c != '\n'));
    }

    #[test]
    fn notes_are_capped() {
        // Many lines: at most MAX_NOTES_LINES, then a cut mark.
        let many = "- line\n".repeat(MAX_NOTES_LINES * 2);
        let text = &notes_for_one("v2.0.0", &many, "1.0.0")[0].text;
        assert_eq!(text.lines().count(), MAX_NOTES_LINES + 1);
        assert_eq!(text.lines().last(), Some("…"));

        // One huge line, multi-byte: cut on a character boundary.
        let huge = "é".repeat(MAX_NOTES_BYTES);
        let text = &notes_for_one("v2.0.0", &huge, "1.0.0")[0].text;
        assert!(text.len() <= MAX_NOTES_BYTES + "…".len());
        assert!(text.ends_with('…'));

        // The budget is shared: later (older) releases are dropped.
        let half = "x".repeat(MAX_NOTES_BYTES / 2 + 1);
        let list = [
            listed("v3.0.0", &half, ""),
            listed("v2.0.0", &half, ""),
            listed("v1.5.0", "dropped", ""),
        ];
        let notes = notes(&list, "1.0.0", "3.0.0");
        assert_eq!(notes.len(), 2);
        let total: usize = notes.iter().map(|n| n.text.len()).sum();
        assert!(total <= MAX_NOTES_BYTES + "…".len(), "{total}");

        // The line budget ends exactly with a release: the dropped older
        // releases are still marked.
        let exact = "- line\n".repeat(MAX_NOTES_LINES);
        let list = [listed("v3.0.0", &exact, ""), listed("v2.0.0", "dropped", "")];
        let notes = self::notes(&list, "1.0.0", "3.0.0");
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].text.lines().count(), MAX_NOTES_LINES + 1);
        assert!(notes[0].text.ends_with("\n…"));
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
    fn each_architecture_gets_its_own_archive() {
        let version = v("1.2.3");
        for (os, arch, name) in [
            ("windows", "x86_64", "windows-x86_64.zip"),
            ("windows", "aarch64", "windows-aarch64.zip"),
            ("linux", "x86_64", "linux-x86_64.tar.gz"),
            ("linux", "aarch64", "linux-aarch64.tar.gz"),
            ("macos", "aarch64", "macos-arm64.zip"),
            ("macos", "x86_64", "macos-x86_64.zip"),
        ] {
            let platform = Platform::for_target(os, arch).expect("supported");
            assert_eq!(
                platform.asset_name(&version),
                format!("pearl-solutions-remote-client-1.2.3-{name}")
            );
        }
        for (os, arch) in [
            ("windows", "x86"),
            ("linux", "arm"),
            ("linux", "riscv64"),
            ("freebsd", "x86_64"),
        ] {
            assert_eq!(Platform::for_target(os, arch), None, "{os} {arch}");
        }
        assert_eq!(
            Platform::current(),
            Platform::for_target(std::env::consts::OS, std::env::consts::ARCH)
        );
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
