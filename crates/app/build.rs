//! Windows only: embeds the application icon and the version information
//! (Explorer "Details" tab) into `pearl-solutions-remote-client.exe`.
//!
//! GPUI loads the window and taskbar icon from resource ID 1 of the
//! executable, so the icon must use that ID. GPUI's own resource file only
//! holds its manifest; the two do not overlap.

use std::env;
use std::fmt::Write as _;
use std::path::PathBuf;

const COMPANY: &str = "Pearl Solutions";
const PRODUCT: &str = "Pearl Solutions Remote Client";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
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
