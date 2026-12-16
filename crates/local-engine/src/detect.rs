//! Shells offered by the profile editor (ADR 0025).
//!
//! * Windows: Windows PowerShell, PowerShell 7 when installed, the Command
//!   Prompt, and each WSL distribution listed by `wsl.exe -l -q` (UTF-16LE
//!   output, read with a timeout and a size limit).
//! * macOS and Linux: `$SHELL`, then the existing entries of `/etc/shells`.
//!
//! [`detect_shells`] blocks (file reads, a child process on Windows): run
//! it on a blocking thread, never on the UI thread. The parsers are pure
//! functions; everything they return is validated and bounded.

use std::io::Read;
use std::path::Path;
#[cfg(any(windows, test))]
use std::process::{Command, Stdio};
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

use domain::{LocalShell, validate_wsl_distribution};

/// Most shells offered.
pub const MAX_SHELLS: usize = 32;
/// Largest `/etc/shells` read, in bytes.
const MAX_SHELLS_FILE_BYTES: u64 = 64 * 1024;
/// Largest `wsl.exe -l -q` output read, in bytes.
pub const MAX_WSL_OUTPUT_BYTES: usize = 64 * 1024;
/// How long `wsl.exe -l -q` may take.
#[cfg(windows)]
const WSL_TIMEOUT: Duration = Duration::from_secs(5);

/// A shell found on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedShell {
    /// Name shown to the user.
    pub label: String,
    /// What a profile stores to run it.
    pub shell: LocalShell,
}

fn program(label: impl Into<String>, program: impl Into<String>) -> DetectedShell {
    DetectedShell {
        label: label.into(),
        shell: LocalShell::Program {
            program: program.into(),
            args: Vec::new(),
        },
    }
}

/// Shells available on this computer, at most [`MAX_SHELLS`]. Blocking.
pub fn detect_shells() -> Vec<DetectedShell> {
    #[cfg(windows)]
    let shells = windows_shells();
    #[cfg(not(windows))]
    let shells = unix_shells();
    shells
}

#[cfg(not(windows))]
fn unix_shells() -> Vec<DetectedShell> {
    let mut paths: Vec<String> = std::env::var("SHELL").into_iter().collect();
    paths.extend(read_shells_file(Path::new("/etc/shells")));
    unique_shells(paths, |path| Path::new(path).is_file())
}

/// Absolute shell paths of `paths` that `exists` accepts, each once, in
/// order, at most [`MAX_SHELLS`].
#[cfg(any(not(windows), test))]
fn unique_shells(paths: Vec<String>, exists: impl Fn(&str) -> bool) -> Vec<DetectedShell> {
    let mut shells: Vec<DetectedShell> = Vec::new();
    for path in paths {
        if shells.len() == MAX_SHELLS {
            break;
        }
        let known = shells
            .iter()
            .any(|s| matches!(&s.shell, LocalShell::Program { program, .. } if *program == path));
        if is_shell_path(&path) && !known && exists(&path) {
            shells.push(program(path.clone(), path));
        }
    }
    shells
}

/// An absolute path without spaces or control characters.
fn is_shell_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= domain::profile::MAX_PATH_BYTES
        && !path.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Reads and parses a `/etc/shells` file; nothing when it is missing or
/// unreadable. At most [`MAX_SHELLS_FILE_BYTES`] are read.
pub fn read_shells_file(path: &Path) -> Vec<String> {
    let mut bytes = Vec::new();
    let read =
        std::fs::File::open(path).and_then(|file| file.take(MAX_SHELLS_FILE_BYTES).read_to_end(&mut bytes));
    match read {
        Ok(_) => parse_etc_shells(&String::from_utf8_lossy(&bytes)),
        Err(_) => Vec::new(),
    }
}

/// Shell paths of a `/etc/shells` file: one absolute path per line;
/// comments (`#`), blank lines and anything else are skipped.
pub fn parse_etc_shells(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| is_shell_path(line))
        .take(MAX_SHELLS * 4)
        .map(str::to_owned)
        .collect()
}

/// Distribution names in the output of `wsl.exe -l -q`: UTF-16LE, maybe
/// with a byte order mark, one name per line. Lines that are not a valid
/// distribution name (messages, garbage) are skipped; at most
/// [`MAX_SHELLS`] names, each once.
pub fn parse_wsl_list(bytes: &[u8]) -> Vec<String> {
    let bytes = &bytes[..bytes.len().min(MAX_WSL_OUTPUT_BYTES)];
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let text = String::from_utf16_lossy(&units);
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        let name = line.trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '\u{feff}');
        if validate_wsl_distribution(name).is_ok() && !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
            if names.len() == MAX_SHELLS {
                break;
            }
        }
    }
    names
}

#[cfg(windows)]
fn windows_shells() -> Vec<DetectedShell> {
    use std::os::windows::process::CommandExt;
    /// No console window flashes while `wsl.exe` runs.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut shells = vec![program("Windows PowerShell", "powershell.exe")];
    if let Some(pwsh) = find_pwsh() {
        shells.push(program("PowerShell 7", pwsh));
    }
    shells.push(program("Command Prompt", "cmd.exe"));
    let mut wsl = Command::new("wsl.exe");
    wsl.args(["-l", "-q"])
        // UTF-8 output would not decode as UTF-16.
        .env_remove("WSL_UTF8")
        .creation_flags(CREATE_NO_WINDOW);
    if let Some(output) = run_bounded(wsl, WSL_TIMEOUT, MAX_WSL_OUTPUT_BYTES) {
        for name in parse_wsl_list(&output) {
            shells.push(DetectedShell {
                label: format!("WSL — {name}"),
                shell: LocalShell::Wsl { distribution: name },
            });
        }
    }
    shells.truncate(MAX_SHELLS);
    shells
}

/// `pwsh.exe` when it is on `PATH`, else its default install path.
#[cfg(windows)]
fn find_pwsh() -> Option<String> {
    let on_path = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("pwsh.exe").is_file()));
    if on_path {
        return Some("pwsh.exe".to_owned());
    }
    let installed = Path::new(&std::env::var_os("ProgramFiles")?).join("PowerShell\\7\\pwsh.exe");
    installed
        .is_file()
        .then(|| installed.to_string_lossy().into_owned())
}

/// Runs `command` and returns its standard output when it succeeds within
/// `timeout` with at most `max_bytes` of output. Otherwise the process is
/// killed and reaped, and `None` is returned.
#[cfg(any(windows, test))]
fn run_bounded(mut command: Command, timeout: Duration, max_bytes: usize) -> Option<Vec<u8>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    let output = child.stdout.take().map(|stdout| {
        let (tx, rx) = std::sync::mpsc::channel();
        // Ends when the output ends, the limit is reached or the process is
        // killed below.
        std::thread::spawn(move || {
            let mut out = Vec::new();
            // One byte more than allowed tells an oversized output apart.
            let read = stdout.take(max_bytes as u64 + 1).read_to_end(&mut out);
            let _ = tx.send(read.map(|_| out));
        });
        rx
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    // The output ends with the process (or with whatever it left running,
    // hence the short bound).
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_secs(1));
    let out = output?.recv_timeout(wait).ok()?.ok()?;
    (status?.success() && out.len() <= max_bytes).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str, bom: bool) -> Vec<u8> {
        let mut bytes = if bom { vec![0xff, 0xfe] } else { Vec::new() };
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    }

    #[test]
    fn wsl_names_are_read_from_utf16() {
        let out = utf16("Ubuntu\r\nDebian\r\nkali-linux\r\n", false);
        assert_eq!(parse_wsl_list(&out), ["Ubuntu", "Debian", "kali-linux"]);
        let out = utf16("Ubuntu-24.04\r\n\r\n", true);
        assert_eq!(parse_wsl_list(&out), ["Ubuntu-24.04"]);
    }

    #[test]
    fn wsl_garbage_is_skipped() {
        // NUL padding, a message instead of names, an odd trailing byte,
        // option-like and duplicate names, invalid UTF-16.
        let mut out = utf16(
            "Ubuntu\0\0\r\nWindows Subsystem for Linux has no installed distributions.\r\n-d\r\nUbuntu\r\n",
            true,
        );
        out.extend([0x00, 0xd8, 0x41, 0x00]); // lone surrogate, then "A"
        out.push(0x42);
        assert_eq!(parse_wsl_list(&out), ["Ubuntu"]);
        assert!(parse_wsl_list(&[]).is_empty());
        assert!(parse_wsl_list(&[0xff]).is_empty());
        // UTF-8 output (WSL_UTF8=1) does not decode as names.
        assert!(parse_wsl_list(b"Ubuntu\nDebian\n").is_empty());
    }

    #[test]
    fn wsl_output_is_bounded() {
        let many: String = (0..1000).map(|i| format!("d{i}\r\n")).collect();
        assert_eq!(parse_wsl_list(&utf16(&many, true)).len(), MAX_SHELLS);
        let huge = utf16(&"a".repeat(MAX_WSL_OUTPUT_BYTES), false);
        assert!(parse_wsl_list(&huge).is_empty(), "the name is cut, then too long");
    }

    #[test]
    fn etc_shells_parsing() {
        let text = "# List of acceptable shells\n\n/bin/bash\n  /bin/zsh  # login\n/usr/local/bin/fish\nnologin\n/bin/with space\n/bin/sh\u{7}\n/bin/bash\n";
        assert_eq!(
            parse_etc_shells(text),
            ["/bin/bash", "/bin/zsh", "/usr/local/bin/fish", "/bin/bash"]
        );
        assert!(parse_etc_shells("").is_empty());
        let long = format!("/{}", "a".repeat(5000));
        assert!(parse_etc_shells(&long).is_empty());
    }

    #[test]
    fn missing_shells_file_gives_nothing() {
        assert!(read_shells_file(Path::new("/nonexistent/pearl-test/shells")).is_empty());
    }

    #[test]
    fn shells_are_unique_existing_and_bounded() {
        let paths = vec![
            "/bin/zsh".to_owned(),
            "relative".to_owned(),
            "/bin/bash".to_owned(),
            "/bin/zsh".to_owned(),
            "/missing".to_owned(),
        ];
        let shells = unique_shells(paths, |p| p != "/missing");
        let labels: Vec<_> = shells.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["/bin/zsh", "/bin/bash"]);
        let many: Vec<String> = (0..100).map(|i| format!("/bin/s{i}")).collect();
        assert_eq!(unique_shells(many, |_| true).len(), MAX_SHELLS);
    }

    #[cfg(unix)]
    #[test]
    fn bounded_commands_are_stopped() {
        let sh = |script: &str| {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            command
        };
        assert_eq!(
            run_bounded(sh("printf hi"), Duration::from_secs(10), 16),
            Some(b"hi".to_vec())
        );
        let started = Instant::now();
        assert_eq!(run_bounded(sh("sleep 30"), Duration::from_millis(200), 16), None);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(
            run_bounded(sh("printf 0123456789"), Duration::from_secs(10), 4),
            None
        );
        assert_eq!(run_bounded(sh("exit 1"), Duration::from_secs(10), 16), None);
        assert_eq!(
            run_bounded(Command::new("/nonexistent/program"), Duration::from_secs(1), 16),
            None
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn detection_lists_absolute_existing_shells() {
        for shell in detect_shells() {
            let LocalShell::Program { program, args } = &shell.shell else {
                panic!("programs only");
            };
            assert!(program.starts_with('/') && args.is_empty());
            assert!(Path::new(program).is_file());
        }
    }
}
