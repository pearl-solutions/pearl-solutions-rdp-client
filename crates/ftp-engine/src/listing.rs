//! Bounded directory listings (`MLSD`, or `LIST` in Unix or DOS format).
//!
//! Listings are server data: they are read line by line, stopped at
//! [`MAX_DIR_ENTRIES`] entries or [`MAX_LISTING_BYTES`], and every name
//! goes through the shared name rules (`is_safe_name`). Lines that are not
//! UTF-8 or cannot be parsed are skipped.

use std::time::UNIX_EPOCH;

use protocol_api::files::{MAX_DIR_ENTRIES, MAX_REMOTE_PATH, RemoteEntry, is_safe_name};
use suppaftp::list::{File, ListParser};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

/// Largest listing read from the server, in bytes.
pub const MAX_LISTING_BYTES: usize = 1024 * 1024;

/// Entries of a listing and whether it was cut at a limit.
pub(crate) struct Entries {
    pub entries: Vec<RemoteEntry>,
    pub truncated: bool,
}

/// Parses one listing line. `None` for unparseable lines, unsafe names,
/// `.`/`..` and the `cdir`/`pdir` entries of `MLSD`.
pub(crate) fn parse_line(line: &str, mlsd: bool) -> Option<RemoteEntry> {
    let file = if mlsd {
        // RFC 3659: "facts; name". A line without a type fact is refused
        // (the parser would read any text as a file name).
        let (facts, _) = line.split_once("; ")?;
        let kind = facts
            .split(';')
            .find_map(|fact| {
                fact.split_once('=')
                    .filter(|(key, _)| key.eq_ignore_ascii_case("type"))
            })?
            .1;
        if kind.eq_ignore_ascii_case("cdir") || kind.eq_ignore_ascii_case("pdir") {
            return None;
        }
        ListParser::parse_mlsd(line).ok()?
    } else {
        // Unix, then DOS format (not `File::try_from`, which also reads any
        // text as an MLST name).
        ListParser::parse_posix(line)
            .or_else(|_| ListParser::parse_dos(line))
            .ok()?
    };
    entry_of(&file)
}

/// The neutral entry of a parsed line, when its name is safe.
pub(crate) fn entry_of(file: &File) -> Option<RemoteEntry> {
    let name = file.name();
    if !is_safe_name(name) {
        return None;
    }
    let modified = file
        .modified()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .filter(|secs| *secs > 0);
    Some(RemoteEntry {
        name: name.to_owned(),
        is_dir: file.is_directory(),
        is_symlink: file.is_symlink(),
        size: u64::try_from(file.size()).unwrap_or(u64::MAX),
        modified,
    })
}

/// Reads a listing from `reader` with the given limits.
pub(crate) async fn read_entries<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    mlsd: bool,
    max_entries: usize,
    max_bytes: usize,
) -> std::io::Result<Entries> {
    let mut entries = Vec::new();
    let mut total = 0usize;
    let mut line = Vec::new();
    loop {
        line.clear();
        // One byte more than the budget, to tell "exactly full" from "over".
        let budget = (max_bytes - total) as u64 + 1;
        let read = match (&mut *reader).take(budget).read_until(b'\n', &mut line).await {
            Ok(read) => read,
            // A TLS data stream closed without close_notify: the caller's
            // control reply decides whether the listing is whole.
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => 0,
            Err(err) => return Err(err),
        };
        if read == 0 {
            break;
        }
        total += read;
        if total > max_bytes {
            return Ok(sorted(entries, true));
        }
        let bytes = line.strip_suffix(b"\n").unwrap_or(&line);
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        let Ok(text) = std::str::from_utf8(bytes) else {
            continue;
        };
        if let Some(entry) = parse_line(text, mlsd) {
            if entries.len() >= max_entries {
                return Ok(sorted(entries, true));
            }
            entries.push(entry);
        }
    }
    Ok(sorted(entries, false))
}

/// [`read_entries`] with the ADR limits.
pub(crate) async fn read_listing<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    mlsd: bool,
) -> std::io::Result<Entries> {
    read_entries(reader, mlsd, MAX_DIR_ENTRIES, MAX_LISTING_BYTES).await
}

fn sorted(mut entries: Vec<RemoteEntry>, truncated: bool) -> Entries {
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Entries { entries, truncated }
}

/// Validates a directory reported by `PWD` (RFC 959 doubles quotes inside
/// the quoted path): absolute, bounded, no control character.
pub(crate) fn parse_pwd(raw: &str) -> Option<String> {
    let path = raw.replace("\"\"", "\"");
    (path.starts_with('/') && path.len() <= MAX_REMOTE_PATH && !path.chars().any(char::is_control))
        .then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mlsd_lines() {
        let file = parse_line("type=file;size=12;modify=20240102030405; report.pdf", true).expect("file");
        assert_eq!(file.name, "report.pdf");
        assert!(!file.is_dir);
        assert_eq!(file.size, 12);
        assert_eq!(file.modified, Some(1_704_164_645));
        let dir = parse_line("type=dir;modify=20240102030405; pub", true).expect("dir");
        assert!(dir.is_dir);
        assert!(parse_line("type=cdir; /home/user", true).is_none());
        assert!(parse_line("type=pdir; ..", true).is_none());
        assert!(parse_line("type=CDir; pub", true).is_none());
        assert!(parse_line("garbage", true).is_none());
    }

    #[test]
    fn list_lines_unix_and_dos() {
        let file = parse_line("-rw-r--r-- 1 owner group 2048 Jan 02 03:04 notes.txt", false).expect("unix");
        assert_eq!(
            (file.name.as_str(), file.size, file.is_dir),
            ("notes.txt", 2048, false)
        );
        let dir = parse_line("drwxr-xr-x 2 owner group 0 Jan 02 2020 docs", false).expect("unix dir");
        assert!(dir.is_dir);
        let dos = parse_line("01-02-20  03:04PM       <DIR>          Folder", false).expect("dos");
        assert!(dos.is_dir);
        assert!(parse_line("total 12", false).is_none());
    }

    #[test]
    fn hostile_names_are_dropped() {
        for name in ["..", ".", "a/b", "a\\b", "c:d", "x\u{1b}[2J"] {
            let line = format!("type=file;size=1; {name}");
            assert!(parse_line(&line, true).is_none(), "{name:?}");
        }
    }

    #[tokio::test]
    async fn listings_are_bounded() {
        let mut text = String::new();
        for i in 0..20 {
            text.push_str(&format!("type=file;size=1; f{i:02}\r\n"));
        }
        let mut reader = text.as_bytes();
        let entries = read_entries(&mut reader, true, 5, usize::MAX / 2)
            .await
            .expect("read");
        assert_eq!(entries.entries.len(), 5);
        assert!(entries.truncated);

        let mut reader = text.as_bytes();
        let entries = read_entries(&mut reader, true, 100, 100).await.expect("read");
        assert!(entries.truncated);
        assert!(entries.entries.len() < 5);

        let mut reader = text.as_bytes();
        let entries = read_entries(&mut reader, true, 100, text.len())
            .await
            .expect("read");
        assert!(!entries.truncated);
        assert_eq!(entries.entries.len(), 20);

        // One huge line never grows past the byte budget.
        let huge = "x".repeat(10_000);
        let mut reader = huge.as_bytes();
        let entries = read_entries(&mut reader, true, 100, 1000).await.expect("read");
        assert!(entries.truncated);
    }

    #[tokio::test]
    async fn invalid_utf8_lines_are_skipped() {
        let mut data = b"type=file;size=1; ok\r\n".to_vec();
        data.extend_from_slice(b"type=file;size=1; bad\xff\r\n");
        let mut reader = data.as_slice();
        let entries = read_entries(&mut reader, true, 100, 10_000).await.expect("read");
        assert_eq!(entries.entries.len(), 1);
        assert_eq!(entries.entries[0].name, "ok");
    }

    #[test]
    fn pwd_paths() {
        assert_eq!(parse_pwd("/home/user").as_deref(), Some("/home/user"));
        assert_eq!(parse_pwd("/a\"\"b").as_deref(), Some("/a\"b"));
        assert_eq!(parse_pwd("relative"), None);
        assert_eq!(parse_pwd("/a\r\nb"), None);
        assert_eq!(parse_pwd(&format!("/{}", "a".repeat(MAX_REMOTE_PATH))), None);
    }
}
