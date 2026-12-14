//! Records where the build comes from (commit, date, compiler) for the
//! "About" dialog, as `PEARL_BUILD_*` compile-time variables.
//!
//! Windows only: embeds the application icon and the version information
//! (Explorer "Details" tab) into `pearl-solutions-remote-client.exe`.
//!
//! GPUI loads the window and taskbar icon from resource ID 1 of the
//! executable, so the icon must use that ID. GPUI's own resource file only
//! holds its manifest; the two do not overlap.

use std::env;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

const COMPANY: &str = "Pearl Solutions";
const PRODUCT: &str = "Pearl Solutions Remote Client";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    build_info();
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

/// What the application is built from, relative to the repository root. The
/// other files (documentation, scripts) do not make a build "modified".
const SOURCES: [&str; 5] = ["crates", "assets", "third_party", "Cargo.toml", "Cargo.lock"];

/// Emits the `PEARL_BUILD_*` variables. Values that cannot be determined
/// (no git, source archive) are empty.
fn build_info() {
    let repo = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("set by cargo")).join("../..");
    // A source archive may be unpacked inside another repository: use git
    // only when this is the top of the work tree.
    let own_repo = git(&repo, &["rev-parse", "--show-prefix"]).is_some_and(|prefix| prefix.is_empty());
    let git = |args: &[&str]| if own_repo { git(&repo, args) } else { None };
    // Run again when a source changes or when HEAD moves, so that the
    // commit, the "modified" flag and the date are never stale. Files that
    // are not linked (tests) count too: they change "modified".
    for source in SOURCES {
        println!("cargo:rerun-if-changed={}", repo.join(source).display());
    }
    for file in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", file]) {
            let path = repo.join(path);
            // Cargo would run the script every time for a missing file.
            if path.exists() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");

    let commit = git(&["rev-parse", "--short=12", "HEAD"]);
    let commit_date = git(&[
        "show",
        "--no-patch",
        "--no-show-signature",
        "--format=%cs",
        "HEAD",
    ]);
    let mut status = vec!["status", "--porcelain", "--"];
    status.extend(SOURCES);
    let modified = git(&status).is_some_and(|changes| !changes.is_empty());

    let rustc = env::var("RUSTC")
        .ok()
        .and_then(|rustc| output(Command::new(rustc).arg("--version")))
        // "rustc 1.90.0 (hash date)" -> "1.90.0"
        .and_then(|line| line.split_whitespace().nth(1).map(str::to_owned));

    for (name, value) in [
        ("COMMIT", commit),
        ("COMMIT_DATE", commit_date),
        ("MODIFIED", Some(modified.to_string())),
        ("TIME", Some(build_time())),
        ("PROFILE", env::var("PROFILE").ok()),
        ("TARGET", env::var("TARGET").ok()),
        ("RUSTC", rustc),
    ] {
        println!("cargo:rustc-env=PEARL_BUILD_{name}={}", value.unwrap_or_default());
    }
}

/// Build time in UTC, or `SOURCE_DATE_EPOCH` for reproducible builds.
fn build_time() -> String {
    let now = env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|seconds| seconds.parse().ok())
        .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok())
        .unwrap_or_else(time::OffsetDateTime::now_utc);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute()
    )
}

/// Output of a git command in the repository, if it succeeds.
fn git(repo: &Path, args: &[&str]) -> Option<String> {
    // `status` must not refresh the index: a build does not write to .git.
    output(
        Command::new("git")
            .arg("--no-optional-locks")
            .args(args)
            .current_dir(repo),
    )
}

fn output(command: &mut Command) -> Option<String> {
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}

fn windows_resources() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let icon = manifest_dir.join("../../assets/brand/icon.ico");
    let icon = icon
        .canonicalize()
        .unwrap_or_else(|err| panic!("missing {} ({err}); run scripts/brand-assets.py", icon.display()));
    println!("cargo:rerun-if-changed={}", icon.display());

    let version = env::var("CARGO_PKG_VERSION").expect("set by cargo");
    let numbers = version_numbers(&version);
    // rc.exe accepts forward slashes; a verbatim prefix (\\?\) is not
    // understood by every resource compiler, so strip it.
    let icon_path = icon.display().to_string().replace('\\', "/");
    let icon_path = icon_path.trim_start_matches("//?/");

    let mut rc = String::new();
    let _ = writeln!(rc, "1 ICON \"{icon_path}\"");
    let _ = write!(
        rc,
        r#"1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "{COMPANY}"
      VALUE "FileDescription", "{PRODUCT}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "pearl-solutions-remote-client"
      VALUE "OriginalFilename", "pearl-solutions-remote-client.exe"
      VALUE "ProductName", "{PRODUCT}"
      VALUE "ProductVersion", "{version}"
      VALUE "LegalCopyright", "MIT License"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );

    let out =
        PathBuf::from(env::var("OUT_DIR").expect("set by cargo")).join("pearl-solutions-remote-client.rc");
    std::fs::write(&out, rc).unwrap_or_else(|err| panic!("cannot write {}: {err}", out.display()));
    if let Err(err) = embed_resource::compile(&out, embed_resource::NONE).manifest_required() {
        panic!("cannot embed the Windows resources (icon, version): {err}");
    }
}

/// `1.2.3-beta` -> `1,2,3,0` (the numeric form VERSIONINFO requires).
fn version_numbers(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or("0");
    let mut parts: Vec<u16> = core.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(4, 0);
    parts.iter().map(u16::to_string).collect::<Vec<_>>().join(",")
}
