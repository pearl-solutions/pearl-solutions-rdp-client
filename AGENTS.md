# AGENTS.md — project instructions

Instructions for AI coding agents and contributors working on this repository.

## 1. General rules

- Answer the project owner in French.
- Write source code, identifiers, comments, documentation, tests, and commit messages in English.
- Read `PLAN.md` before making architectural changes.
- Make small, focused changes. Do not reformat, rename, or modify unrelated files.
- Do not assume a feature is supported merely because a dependency advertises it; verify it on the target platforms.
- Do not claim a build, test, protocol feature, or platform is verified unless it was actually tested.
- Do not commit, push, create branches or tags, or open pull requests unless the owner explicitly asks.
- Never access, print, copy, or expose secrets. Do not inspect local credential stores, private keys, passwords, tokens, or secret environment files.
- Never include credentials, private keys, host fingerprints tied to private infrastructure, personal data, or connection details that could identify a private system in logs, test fixtures, reports, or commit messages.
- Treat data received from remote servers, terminal streams, imported profiles, and protocol responses as untrusted input.

## 2. Architecture rules

- Keep the domain layer independent of GPUI, Tokio implementation details, FreeRDP, and storage.
- Keep network and protocol work out of the GPUI presentation layer.
- Never perform blocking I/O, database operations, expensive decoding, or long-running work on the UI thread.
- The Session Manager owns session lifecycle and state. A tab or window is only a view/reference to a session; it must not own the network connection.
- Switching tabs, hiding a view, moving a tab between windows, or closing a view must not implicitly disconnect its session.
- Closing a session must be an explicit operation, separate from detaching or closing its view.
- Keep SSH and RDP engines isolated behind clear interfaces. Do not force protocol-specific behaviour into an abstraction that loses important protocol semantics.
- A failure in one session must not bring down other sessions or the whole application.
- Use typed commands and events between the UI, application services, and session engines.
- Bound event queues and buffers. Define backpressure behaviour for terminal output, RDP frames, and file transfers.
- Make session state transitions explicit and test invalid transitions.
- Do not add automatic reconnection, command execution, device redirection, tunnels, or other externally visible behaviour without an explicit product decision.

## 3. Async, performance, and resource management

- Use Tokio for asynchronous network and background work where appropriate.
- Keep UI updates event-driven; avoid tight polling loops.
- Use cancellation and shutdown paths for every long-lived task.
- Ensure tasks terminate when their session is explicitly closed.
- Do not accumulate unbounded terminal output, RDP frames, transfer chunks, or diagnostic events.
- Avoid unnecessary copies of large buffers; document ownership and lifetime rules when sharing memory.
- Keep background sessions connected when their tabs are not visible. Rendering may be throttled only when it does not interrupt protocol processing or session health.
- Add benchmarks before making performance claims or introducing complex optimizations.
- Measure CPU, memory, frame latency, and behaviour with multiple simultaneous sessions on documented reference machines.

## 4. Security rules

- Store passwords, tokens, and private-key material only through the operating system credential store/keychain abstraction.
- Never store secrets in SQLite, TOML, JSON, source files, fixtures, logs, crash reports, or default exports.
- Never log terminal contents by default.
- Redact credentials and sensitive connection data from errors and diagnostics.
- SSH host keys must be verified. A first-seen key requires explicit user confirmation; a changed known key must not be silently accepted.
- Do not silently downgrade SSH algorithms or authentication security.
- RDP certificate validation must be enabled. Never accept all certificates by default.
- Keep RDP device, drive, printer, smart-card, port, and microphone redirection disabled. Audio playback, the clipboard (text and files), and the graphics pipeline are per-profile options, on for new profiles by owner decision (ADR 0017); never enable them for imported profiles or behind the user's back.
- Do not add insecure TLS settings, permissive host-key callbacks, hard-coded credentials, or security bypasses to make tests pass.
- Validate imported profiles and all data received from remote systems. Apply size limits and reject malformed input safely.
- Do not expose a local listening service or network endpoint unless it is required, documented, and explicitly enabled.
- Minimize unsafe Rust and FFI. Every `unsafe` block must have a concise `// SAFETY:` comment explaining the invariant.
- Keep FreeRDP FFI in the dedicated `rdp-ffi` crate. Do not call native FreeRDP APIs directly from GPUI components.
- Respect thread-safety, pointer ownership, callback lifetime, and native-resource destruction rules. Wrap native handles in RAII types.
- Consider process isolation for the RDP engine when changing its threading or crash-handling model; document the decision before implementation.
- Do not add telemetry that sends user or connection data remotely by default.

## 5. Dependencies and native libraries

- Do not add a dependency without a clear technical reason.
- Prefer maintained crates with active security response, a compatible licence, and a suitable release history.
- Check dependency licences and transitive native-library obligations before adding or upgrading dependencies.
- Update the dependency and licence documentation when introducing a dependency that affects distribution.
- Keep `Cargo.lock` committed for application binaries.
- Run dependency and security audits when changing dependencies.
- Pin or constrain native FreeRDP build inputs and document how they are obtained and built.
- Do not replace a proven protocol implementation with a home-grown parser or protocol implementation without an explicit architecture decision.
- Verify compatibility between `russh` and `russh-sftp` before upgrading either dependency.

## 6. Rust and code quality conventions

- Use stable Rust unless a specific GPUI or dependency requirement justifies a documented toolchain choice.
- Prefer clear, typed APIs and explicit error types at crate boundaries.
- Avoid panics in normal runtime paths. Handle network, authentication, parsing, storage, and platform errors explicitly.
- Do not use `.unwrap()` or `.expect()` on user input, network data, filesystem state, credentials, or runtime operations. In tests, they are acceptable when failure should fail the test.
- Keep public APIs minimal and document their contracts.
- Use `thiserror` for library/domain errors and `anyhow` at application boundaries where contextual errors are useful.
- Use `tracing` for structured diagnostics. Do not use `println!` or `dbg!` for production logging.
- Add tests for changed logic, especially session lifecycle, security decisions, parsing, storage migrations, and error handling.
- Run `cargo fmt` and Clippy on changed Rust code.
- Do not silence lints broadly. Explain and scope any necessary allowance.
- UI: dialogs (modals) have no coloured strip or band at the top. Build every dialog with `plain_modal` in `crates/ui/src/root.rs`; show danger or emphasis inside the body (red frame, danger button) instead.

## 7. Testing and verification

Before handing back a change:

1. Run `cargo fmt --all -- --check`.
2. Run `cargo clippy --workspace --all-targets -- -D warnings` where the platform/toolchain supports it.
3. Run the relevant unit and integration tests.
4. Run the relevant platform build when native dependencies or platform code changed.
5. Report commands that were run and whether they passed.
6. State clearly which tests or platforms could not be verified.

Testing requirements:

- Every change to session state transitions must include tests for valid and invalid transitions.
- Every change to tab/window lifecycle must verify that hiding, detaching, moving, and closing views do not unexpectedly terminate sessions.
- SSH changes must cover host-key verification and relevant authentication/error paths.
- RDP/FFI changes must cover native resource lifetime, callbacks, shutdown, and error paths where practical.
- Storage changes must include migration and backward-compatibility tests.
- Imported or remote data parsing must include malformed and oversized input tests.
- Performance-sensitive changes must include a reproducible benchmark or measurement when practical.
- Do not use real production hosts, credentials, or private keys in automated tests.

## 8. Documentation

- Update `PLAN.md` when an agreed architectural decision changes.
- Add or update an ADR in `docs/decisions/` for significant choices, including protocol engine changes, FFI boundaries, threading, process isolation, storage, credentials, or packaging.
- Update the relevant documentation when a command, setting, protocol capability, platform requirement, security property, or installation procedure changes.
- Document limitations and platform-specific behaviour rather than implying universal support.
- Keep examples free of real hostnames, usernames, addresses, fingerprints, tokens, and secrets.

## 9. Commit rules

Follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/).

### Format

`<type>(<scope>): <summary>`

Use no scope only when the change affects the project broadly.

### Types

- `feat`: new user-visible capability.
- `fix`: bug fix or reliability correction.
- `perf`: performance improvement without intended behaviour change.
- `refactor`: internal restructuring without intended behaviour change.
- `docs`: documentation-only change.
- `test`: tests only.
- `build`: dependencies, Cargo configuration, native build, packaging, or build scripts.
- `ci`: CI workflows and automation.
- `style`: formatting or comments only.
- `chore`: maintenance that does not fit another type.
- `revert`: revert a previous commit; identify the reverted commit in the body.

### Scopes

Use the narrowest relevant scope:

- `app`
- `ui`
- `domain`
- `session`
- `ssh`
- `sftp`
- `rdp`
- `terminal`
- `storage`
- `credentials`
- `platform`
- `security`
- `deps`
- `build`
- `packaging`
- `ci`
- `docs`
- `tests`

### Message requirements

- Write commit messages in English.
- Use the imperative mood and a lowercase summary: `add`, `fix`, `prevent`, `support`.
- Keep the title under 72 characters.
- Do not end the title with a period.
- Leave a blank line between the title and body.
- Add a concise body when the title does not explain the reason or impact.
- Wrap body lines at approximately 72 characters.
- Explain relevant migration, packaging, security, or compatibility impact.
- Split unrelated changes into separate commits.
- Mark breaking changes with `!` before the colon and add a `BREAKING CHANGE:` footer.
- Never include secrets, private infrastructure details, or personal data in a commit message.
- Do not claim tests passed unless they were run.
- Do not add a co-author trailer unless the actual contributor identity and address are explicitly configured by the project owner.

### Examples

```text
feat(session): keep connections alive when switching tabs
```

```text
fix(rdp): release native resources after connection failure
```

```text
perf(terminal): bound pending output events
```

```text
refactor(ssh): separate transport from terminal state
```

```text
build(rdp): pin FreeRDP build configuration
```

```text
docs(security): document host key verification policy
```

```text
feat(credentials)!: migrate secrets to the system keychain

BREAKING CHANGE: existing locally stored credentials must be
re-entered after upgrading.
```

## 10. Handoff report

At the end of a task, report briefly in French:

- what changed;
- the important files or crates affected;
- commands and tests executed, with results;
- what was not tested and why;
- security, migration, packaging, or compatibility implications;
- whether the working tree remains uncommitted.

Do not state that a task is complete if required checks failed or important platform behaviour remains unverified.
