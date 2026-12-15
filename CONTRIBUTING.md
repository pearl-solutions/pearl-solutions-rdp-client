# Contributing

Thank you for helping. This file is the short version; the full rules for
code, tests, security and commits are in [`AGENTS.md`](AGENTS.md), which
applies to human contributors and AI coding agents alike.

## Security issues

Do not report vulnerabilities in public issues or pull requests. Follow
[`SECURITY.md`](SECURITY.md) (GitHub private vulnerability reporting).

## Before you start

- Read [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for the layers and the
  session model, and [`PLAN.md`](PLAN.md) before an architectural change.
- Significant choices (protocol engines, FFI boundaries, threading, storage,
  credentials, packaging) need an architecture decision record in
  [`docs/decisions/`](docs/decisions/). Open an issue first to discuss them.
- New externally visible behaviour (tunnels, automatic reconnection, device
  redirection, command execution...) needs a product decision from the
  maintainers before work starts.

## Build and test

Requirements and platform notes are in [`docs/BUILDING.md`](docs/BUILDING.md).
Before you open a pull request, run:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On macOS without a full Xcode, add `--features gpui/runtime_shaders` to the
Clippy and test commands (see `docs/BUILDING.md`).

Say in the pull request which commands you ran, on which platform, and what
you could not test. Do not claim a platform or a protocol feature works unless
you tested it.

## Rules that matter most

- Keep changes small and focused; do not reformat unrelated code.
- Add tests for changed logic: session state transitions, security decisions,
  parsing of remote or imported data (with malformed and oversized input),
  storage migrations and backward compatibility.
- Never put secrets, private keys, real host names, addresses, user names or
  fingerprints in code, tests, logs, issues or commit messages. Tests use only
  local resources.
- No blocking I/O on the UI thread; no `unwrap()`/`expect()` on user input,
  network data or runtime operations; every `unsafe` block has a
  `// SAFETY:` comment.
- A new dependency needs a clear reason and a compatible licence
  (`deny.toml`); update [`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md) when it
  affects distribution.
- Update the documentation when a command, setting, protocol capability,
  platform requirement or security property changes.

## Commits

Follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/),
in English: `<type>(<scope>): <summary>`, imperative and lowercase, title
under 72 characters, for example `fix(ssh): reject changed host keys`. Types,
scopes and message rules are listed in `AGENTS.md` §9.

## Licence

The project is under the MIT licence ([`LICENSE`](LICENSE)). By contributing,
you agree that your contribution is released under the same licence.
