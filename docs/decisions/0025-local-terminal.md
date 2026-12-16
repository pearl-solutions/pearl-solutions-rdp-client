# 0025 — Local terminal

- Date: 2026-12-16
- Status: accepted (product decision of the project owner: a local shell in
  a tab, like Windows Terminal, quick or saved, including custom commands).
  Amends §2 of `AGENTS.md` ("no command execution without an explicit
  product decision"): this ADR is that decision, for local terminals only.

## Context
Administrators keep a local shell next to their SSH and RDP sessions
(PowerShell, `cmd`, WSL, bash/zsh). Opening it in the same window, with the
same tabs, background sessions and workspaces, avoids a second terminal
application. The terminal engine (`alacritty_terminal`) already renders SSH
sessions, and its `tty` module starts a program in a pseudo-terminal on
Unix (`openpty`) and on Windows (ConPTY).

## Options
1. `alacritty_terminal::tty`, already in the dependency tree: Unix PTY and
   Windows ConPTY behind one API, used by Alacritty itself.
2. `portable-pty` (WezTerm): a second PTY abstraction and new dependencies.
3. Our own `openpty`/ConPTY code: more unsafe code for no gain.

## Decision
Option 1, in a new `local-engine` crate (`pearl-local-engine`).

- **Profile.** `Protocol::Local` (storage id `local`) and
  `LocalTerminalOptions`: the shell (`Default`, `Program { program, args }`
  or `Wsl { distribution }`), an optional start folder (the user's home
  folder, `HOME` or `USERPROFILE`, when empty, since Alacritty does not
  change folder and a packaged application may run in `/`) and the
  scrollback.
  Host, user name and port are not used and must be empty / 0 (refused
  otherwise). The program is at most 4,096 bytes, at most 32 arguments of at
  most 1,024 characters each, no control character anywhere; WSL
  distribution names are `[A-Za-z0-9._-]`, at most 64 characters, not
  starting with `-`. No secret is ever stored for a local terminal.
- **Storage schema 4** rebuilds `connection_profiles` (like schema 3) so
  that the `protocol` check allows `local` and `port` may be 0 only for
  `local`. Rows are copied unchanged; known hosts are not touched.
- **Shells offered.** Detected off the UI thread when the form shows a
  local terminal. Windows: Windows PowerShell, PowerShell 7 (`pwsh.exe` on
  the `PATH` or in `%ProgramFiles%\PowerShell\7`), `cmd.exe`, and one entry
  per WSL distribution from `wsl.exe -l -q` (UTF-16LE output, `WSL_UTF8`
  removed from its environment, no console window, 5 s timeout, output
  capped at 64 KiB, names validated). macOS and Linux: `$SHELL` and the
  existing entries of `/etc/shells` (file capped at 64 KiB). At most 32
  shells. Detected shells are stored as `Program` (WSL as `Wsl`); "Default
  shell" stores `Default`, resolved by Alacritty when the session starts:
  the user's login shell (through `/usr/bin/login -flp` on macOS) and
  `powershell` on Windows. **Custom command** takes a program and
  arguments separated by spaces (no quoting).
- **Quick terminal.** The **+** button after the last tab and
  `Ctrl+Alt+T` open the default shell in a new tab without saving anything.
  These sessions behave like the others (background, other window, close)
  but are never written to a workspace, since they have no saved profile.
  `Ctrl+Alt+T` is bound where the other `Ctrl+Alt` shortcuts are, so it
  works inside a session and is not sent to it. GNOME and some Linux
  desktops use `Ctrl+Alt+T` to open their own terminal and get it first;
  the button still works there.
- **Engine.** `tty::new` and all PTY I/O run on one dedicated thread per
  session (`local-terminal`), waiting with `polling` (the poller Alacritty
  uses) on the PTY and the child-exit event. The async engine task talks to
  it through a mailbox and `Poller::notify`. Output is read in 64 KiB
  chunks, at most 1 MiB per wake-up, and fed to the shared terminal like
  SSH output; pending input is capped at 1 MiB (excess is dropped with a
  warning). Resizes go to the terminal model and to the PTY
  (`TIOCSWINSZ` done by the engine on Unix, because Alacritty's own
  `on_resize` exits the process when the ioctl fails; ConPTY resize on
  Windows). The environment adds `TERM=xterm-256color` and
  `COLORTERM=truecolor` on Unix; Alacritty also sets `WINDOWID=0`. On
  Windows a program path with a space is quoted (Alacritty puts it
  unquoted at the start of the command line) and the arguments are
  escaped for the C runtime.
- **End of the program** is a normal end: the terminal shows
  `[process exited with code N]` and the session becomes Disconnected;
  **Reconnect** starts the program again. A program that cannot be started
  fails the session with a message that names neither the program nor its
  arguments (only the OS error kind).
- **Explicit close** (or application shutdown) ends the program: on Unix
  `SIGHUP` to its process group, up to 1 s for it to leave, then `SIGKILL`
  to the group; the thread then stops. On Windows closing the ConPTY ends
  the console programs attached to it; the pending output is read first,
  because closing it waits for that output before Windows 11 24H2. The
  engine waits at most 5 s for the thread, then leaves it to end on its
  own. Closing or hiding a tab never ends the session, as for SSH.
- **File explorer** is not available for local terminals.

## Security
- Running a local program is what the user asks for; it runs with the
  user's own rights and environment, as in any terminal. The application
  never runs a program the user did not choose in the form or as the
  default shell.
- **Imports** (JSON and the encrypted archive of ADR 0023) skip local
  terminals whose shell is a `Program` (custom commands and detected shells
  alike), with the reason in the import report: a shared file must not be
  able to plant a command that runs on a click. `Default` and `Wsl` local
  terminals are imported. Exports include local terminals unchanged. A
  secret found in an archive for a local terminal is dropped.
- Terminal content, programs and arguments are never logged; the logs keep
  the session identifier, "started", the exit code and failures.
- One `unsafe` block registers the PTY with the poller (the descriptors live
  as long as the registration, which is removed before the PTY is
  dropped); two call `ioctl(TIOCSWINSZ)` and `kill` on Unix. Each has a
  `// SAFETY:` comment.

## Dependencies
`polling` 3 and `libc` 0.2 become direct dependencies of
`pearl-local-engine`; both were already in the graph through
`alacritty_terminal` (no new crate, no licence change).

## Consequences and limits
- Tested on macOS (Unix PTY, `/bin/sh` programs, close of a program that
  ignores `SIGHUP`). Windows (ConPTY, PowerShell, `cmd`, PowerShell 7
  detection) and WSL detection and start have not been run yet; Linux is
  expected to behave like macOS but was not run.
- Arguments of a custom command cannot contain spaces (no quoting).
- On Unix, Alacritty's `Pty` drop sends `SIGHUP` to the program's PID
  even when the engine has already reaped it; a PID reused in that
  instant would get the signal. Not fixable without changing the
  dependency; the window is a few microseconds on the PTY thread.
- On Windows, a program started from `cmd` that detaches from the console
  may outlive the session; Unix background jobs started with `setsid` or
  `nohup` may too.
