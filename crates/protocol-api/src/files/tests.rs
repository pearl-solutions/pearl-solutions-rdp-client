use super::*;

#[test]
fn safe_names() {
    for ok in ["file.txt", "a b", ".hidden", "été", "x..y"] {
        assert!(is_safe_name(ok), "{ok}");
    }
    let long = "a".repeat(MAX_NAME_LEN + 1);
    for bad in [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "c:",
        "a\nb",
        "a\0b",
        "\u{1b}[31m",
        long.as_str(),
    ] {
        assert!(!is_safe_name(bad), "{bad:?}");
    }
}

#[test]
fn new_names_are_validated_and_trimmed() {
    for ok in ["file.txt", "a b", ".hidden", "été", "x..y", "dir"] {
        assert_eq!(validate_new_name(ok), Ok(()), "{ok}");
        assert_eq!(normalize_new_name(ok).as_deref(), Ok(ok));
    }
    assert_eq!(normalize_new_name("  report.txt \t").as_deref(), Ok("report.txt"));
    assert_eq!(validate_new_name(" x"), Err(NameError::SurroundingWhitespace));
    assert_eq!(validate_new_name("x "), Err(NameError::SurroundingWhitespace));
    let max = "a".repeat(MAX_NAME_LEN);
    assert_eq!(validate_new_name(&max), Ok(()));
    let long = "a".repeat(MAX_NAME_LEN + 1);
    // Multi-byte characters count in bytes.
    let long_multibyte = "é".repeat(MAX_NAME_LEN / 2 + 1);
    for (bad, expected) in [
        ("", NameError::Empty),
        ("  ", NameError::Empty),
        (".", NameError::Reserved),
        (" .. ", NameError::Reserved),
        ("a/b", NameError::ForbiddenCharacter),
        ("/", NameError::ForbiddenCharacter),
        ("a\\b", NameError::ForbiddenCharacter),
        ("c:", NameError::ForbiddenCharacter),
        ("a\0b", NameError::ForbiddenCharacter),
        ("a\u{7f}b", NameError::ForbiddenCharacter),
        ("\u{1b}[31m", NameError::ForbiddenCharacter),
        (long.as_str(), NameError::TooLong),
        (long_multibyte.as_str(), NameError::TooLong),
    ] {
        assert_eq!(normalize_new_name(bad), Err(expected), "{bad:?}");
    }
}

#[test]
fn entry_paths_validate_the_directory() {
    assert_eq!(entry_path("/home/u", "f").expect("path"), "/home/u/f");
    assert_eq!(entry_path("", "f"), Err(FsError::UnsafeName));
    assert_eq!(entry_path("/a\nb", "f"), Err(FsError::UnsafeName));
    let deep = format!("/{}", "d".repeat(MAX_REMOTE_PATH));
    assert_eq!(entry_path(&deep, "f"), Err(FsError::UnsafeName));
    assert_eq!(
        new_entry_path("/home/u", " f"),
        Err(FsError::InvalidName(NameError::SurroundingWhitespace))
    );
}

#[test]
fn join_and_parent() {
    assert_eq!(join_remote("/home/u", "f").expect("join"), "/home/u/f");
    assert_eq!(join_remote("/", "f").expect("join"), "/f");
    assert!(join_remote("/tmp", "../etc/passwd").is_err());
    let near_limit = format!("/{}", "d".repeat(MAX_REMOTE_PATH - 2));
    assert_eq!(join_remote(&near_limit, "file"), Err(FsError::UnsafeName));
    assert_eq!(remote_parent("/home/u/dir"), "/home/u");
    assert_eq!(remote_parent("/home"), "/");
    assert_eq!(remote_parent("/"), "/");
    assert_eq!(remote_parent("/home/u/"), "/home");
    assert_eq!(remote_parent("relative"), "/");
}

#[test]
fn local_names_never_overwrite() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), b"keep").expect("write");
    assert_eq!(
        create_free_local_file(dir.path(), "a.txt").expect("free"),
        dir.path().join("a (1).txt")
    );
    // The name is claimed: the next call picks the next one.
    assert_eq!(
        create_free_local_file(dir.path(), "a.txt").expect("free"),
        dir.path().join("a (2).txt")
    );
    assert_eq!(std::fs::read(dir.path().join("a.txt")).expect("read"), b"keep");
    assert_eq!(
        create_free_local_file(dir.path(), "noext").expect("free"),
        dir.path().join("noext")
    );
    assert_eq!(
        create_free_local_file(dir.path(), "noext").expect("free"),
        dir.path().join("noext (1)")
    );
    // A hidden name keeps its leading dot.
    std::fs::write(dir.path().join(".env"), b"x").expect("write");
    assert_eq!(
        create_free_local_file(dir.path(), ".env").expect("free"),
        dir.path().join(".env (1)")
    );
    assert_eq!(
        create_free_local_file(dir.path(), "../x"),
        Err(FsError::UnsafeName)
    );
    assert_eq!(create_free_local_file(dir.path(), ""), Err(FsError::UnsafeName));
}

#[test]
fn concurrent_claims_get_distinct_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths: Vec<PathBuf> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| create_free_local_file(dir.path(), "report.pdf").expect("claim")))
            .collect();
        handles.into_iter().map(|h| h.join().expect("thread")).collect()
    });
    let unique: std::collections::BTreeSet<_> = paths.iter().collect();
    assert_eq!(unique.len(), 8);
}

#[test]
fn numbered_names_stay_within_the_length_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let long = format!("{}.txt", "é".repeat((MAX_NAME_LEN - 4) / 2));
    assert!(is_safe_name(&long));
    let first = create_free_local_file(dir.path(), &long).expect("first");
    let second = create_free_local_file(dir.path(), &long).expect("second");
    assert_ne!(first, second);
    let name = second.file_name().and_then(|n| n.to_str()).expect("name");
    assert!(name.len() <= MAX_NAME_LEN && name.ends_with(" (1).txt"), "{name}");
    let folder = "d".repeat(MAX_NAME_LEN);
    create_free_local_dir(dir.path(), &folder).expect("folder");
    let numbered = create_free_local_dir(dir.path(), &folder).expect("numbered");
    assert!(numbered.is_dir());
}

#[test]
fn part_files_commit_or_leave_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), b"keep").expect("write");
    // A leftover of an earlier crash does not block the download.
    std::fs::write(dir.path().join(".pearl-download-0.part"), b"old").expect("write");
    let (part, mut file) = PartFile::create(dir.path(), "a.txt").expect("part");
    std::io::Write::write_all(&mut file, b"new").expect("write");
    drop(file);
    let path = part.commit().expect("commit");
    assert_eq!(path, dir.path().join("a (1).txt"));
    assert_eq!(std::fs::read(&path).expect("read"), b"new");
    assert_eq!(std::fs::read(dir.path().join("a.txt")).expect("read"), b"keep");

    // Dropped (failure, cancellation or a dropped future): both files go.
    let before = std::fs::read_dir(dir.path()).expect("readdir").count();
    let (part, file) = PartFile::create(dir.path(), "b.txt").expect("part");
    assert_eq!(
        std::fs::read_dir(dir.path()).expect("readdir").count(),
        before + 2
    );
    drop(file);
    drop(part);
    assert_eq!(std::fs::read_dir(dir.path()).expect("readdir").count(), before);
    assert!(!dir.path().join("b.txt").exists());
}

#[test]
fn local_folder_names_never_overwrite() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        create_free_local_dir(dir.path(), "my.folder").expect("free"),
        dir.path().join("my.folder")
    );
    // The whole name is kept: a folder has no extension.
    assert_eq!(
        create_free_local_dir(dir.path(), "my.folder").expect("free"),
        dir.path().join("my.folder (1)")
    );
    assert_eq!(create_free_local_dir(dir.path(), ".."), Err(FsError::UnsafeName));
}

#[cfg(unix)]
#[test]
fn dangling_links_are_never_replaced() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::os::unix::fs::symlink(dir.path().join("missing"), dir.path().join("a.txt")).expect("symlink");
    assert_eq!(
        create_free_local_file(dir.path(), "a.txt").expect("free"),
        dir.path().join("a (1).txt")
    );
    assert!(!dir.path().join("missing").exists());
}

struct NoFs;

impl RemoteFs for NoFs {
    fn home(&self) -> BoxFuture<'_, Result<String, FsError>> {
        Box::pin(async { Err(FsError::NotConnected) })
    }
    fn list<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Listing, FsError>> {
        Box::pin(async { Err(FsError::NotConnected) })
    }
    fn download<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a Path,
        _: &'a CancellationToken,
        _: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<PathBuf, FsError>> {
        Box::pin(async { Err(FsError::NotConnected) })
    }
    fn upload<'a>(
        &'a self,
        _: &'a Path,
        _: &'a str,
        _: &'a CancellationToken,
        _: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async { Err(FsError::NotConnected) })
    }
    fn create_dir<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async { Err(FsError::NotConnected) })
    }
    fn rename<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async { Err(FsError::NotConnected) })
    }
    fn remove_file<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async { Err(FsError::NotConnected) })
    }
    fn remove_empty_dir<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async { Err(FsError::NotConnected) })
    }
}

#[tokio::test]
async fn file_slot_is_filled_and_cleared() {
    let slot = FileSlot::new();
    assert!(slot.get().is_none());
    assert!(!slot.is_connected());
    slot.set(Arc::new(NoFs));
    let fs = slot.get().expect("connected");
    assert!(slot.is_connected());
    assert_eq!(fs.home().await, Err(FsError::NotConnected));
    assert_eq!(format!("{slot:?}"), "FileSlot { connected: true }");
    slot.clear();
    assert!(slot.get().is_none());
    // A clone taken before keeps working until it is dropped; the slot
    // itself no longer hands out the old connection.
    drop(fs);
    assert_eq!(format!("{slot:?}"), "FileSlot { connected: false }");
}

#[test]
fn debug_output_never_contains_names_or_paths() {
    let entry = RemoteEntry {
        name: "secret-report.pdf".into(),
        is_dir: false,
        is_symlink: false,
        size: 3,
        modified: Some(-1),
    };
    let listing = Listing {
        path: "/home/secret-user".into(),
        entries: vec![entry.clone()],
        truncated: false,
    };
    for text in [format!("{entry:?}"), format!("{listing:?}")] {
        assert!(!text.contains("secret"), "{text}");
    }
    let surface = crate::SessionSurface::Files {
        files: FileSlot::new(),
    };
    assert_eq!(format!("{surface:?}"), "SessionSurface::Files");
}

#[test]
fn outcome_completeness() {
    let failed = TreeOutcome {
        failed: 1,
        ..TreeOutcome::default()
    };
    assert!(!failed.is_complete());
    assert!(TreeOutcome::default().is_complete());
}

#[test]
fn errors_never_name_files() {
    assert_eq!(
        FsError::TooDeep.to_string(),
        "the folder is nested too deeply (maximum 32 levels)"
    );
    assert!(FsError::TooManyEntries.to_string().contains("10000"));
    assert_eq!(
        FsError::local(&std::io::Error::from(std::io::ErrorKind::NotFound)),
        FsError::Local(std::io::ErrorKind::NotFound)
    );
    assert_eq!(TreeLimits::default().max_depth, MAX_TREE_DEPTH);
    assert_eq!(TreeLimits::default().max_entries, MAX_TREE_ENTRIES);
}
