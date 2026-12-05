//! End-to-end check against the real GitHub releases: needs the network,
//! so it is ignored by default. Run with
//! `cargo test -p pearl-updater --test github -- --ignored`.

use updater::install::Layout;
use updater::{Endpoints, Platform, Updater, Version, archive};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs network access to github.com"]
async fn latest_github_release_downloads_verifies_and_installs() {
    let platform = Platform::current().expect("published platform");
    // Pretend to be an old version so that the latest release is offered.
    let updater = Updater::new(Version::new(0, 0, 1), Endpoints::github()).expect("updater");
    let release = updater
        .latest_release()
        .await
        .expect("check")
        .expect("a published release");
    assert!(release.page_url.starts_with("https://github.com/"));

    let root = tempfile::tempdir().expect("dir");
    let archive_path = updater
        .download(&release, platform, &root.path().join("download"), &|_, _| {})
        .await
        .expect("download and checksum");
    let extracted = root.path().join("new");
    archive::extract(&archive_path, &extracted).expect("extract");

    // Install over a fake copy of the current layout.
    let layout = match platform.os {
        "windows" => {
            let dir = root.path().join("installed");
            std::fs::create_dir_all(&dir).expect("dir");
            std::fs::write(dir.join("freerdp3.dll"), b"old").expect("write");
            let exe = dir.join("pearl-solutions-remote-client.exe");
            std::fs::write(&exe, b"old").expect("write");
            Layout::detect("windows", &exe).expect("layout")
        }
        "macos" => {
            let bundle = root.path().join("Pearl Solutions Remote Client.app");
            let exe = bundle.join("Contents/MacOS/pearl-solutions-remote-client");
            std::fs::create_dir_all(exe.parent().expect("parent")).expect("dir");
            std::fs::write(&exe, b"old").expect("write");
            Layout::detect("macos", &exe).expect("layout")
        }
        _ => {
            let exe = root.path().join("bin/pearl-solutions-remote-client");
            std::fs::create_dir_all(exe.parent().expect("parent")).expect("dir");
            std::fs::write(&exe, b"old").expect("write");
            Layout::detect("linux", &exe).expect("layout")
        }
    };
    layout.apply(&extracted).expect("install");
    layout.cleanup();
}
