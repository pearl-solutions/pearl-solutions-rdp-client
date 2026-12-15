# 0020 — SSH agent authentication

- Date: 2026-12-15
- Status: accepted (product decision of the project owner: offer SSH agent
  authentication; PLAN.md listed it under phase 6)

## Context
SSH profiles could authenticate with a password or a private key file the
application reads. Users who keep their keys in an agent (OpenSSH
`ssh-agent`, the Windows OpenSSH agent, Pageant, a hardware token or a
password manager acting as an agent) had to export the key to a file. russh
0.65 ships an agent client: `AgentClient` with `connect_env`/`connect_uds`
on Unix and `connect_named_pipe`/`connect_pageant` on Windows, and
`client::Handle::authenticate_publickey_with` that signs through any
`Signer`.

## Options
1. Keep key files only.
2. Use the agent for authentication only, never forward it to the server.
3. Also forward the agent to the server (`ssh -A`).

## Decision
Option 2.

- **Profile.** `SshAuthMethod::Agent` (JSON `{"method":"agent"}`), a unit
  variant next to `Password` and `PublicKey`. No secret is stored or asked:
  `credential_need` and `credential_retry` return no prompt for agent
  profiles. The JSON tag is additive, so no storage migration is needed.
- **Where the agent is found.** Unix: `SSH_AUTH_SOCK`. Windows: the path in
  `SSH_AUTH_SOCK` if set (a named pipe), otherwise the Windows OpenSSH agent
  pipe `\\.\pipe\openssh-ssh-agent`, otherwise Pageant. The agent connection
  is opened for each authentication and closed right after it; it is never
  kept for the session.
- **Keys tried.** The identities (keys and certificates) the agent lists,
  in its order, at most **5** (`MAX_AGENT_IDENTITIES`), so a large agent does not exhaust the server's `MaxAuthTries`
  (OpenSSH default 6). A key the agent refuses to sign with moves on to the
  next one. RSA keys sign with the strongest hash the server announces
  (`best_supported_rsa_hash`), as for key files.
- **Time budget.** Listing and signing get their own budget of
  `max(connect_timeout, 60 s)`, so a confirmation prompt (`ssh-add -c`, a
  FIDO touch, a GUI agent) has time to be answered. Connecting to a busy
  Windows pipe is covered by the same budget.
- **Failures.** No agent reachable, `SSH_AUTH_SOCK` not set, an empty agent
  or an agent reply that cannot be parsed fail with `Credentials` and a clear
  message; keys all refused by the server fail with `Authentication`. A
  server that limits attempts (OpenSSH `MaxAuthTries`) may close the
  connection instead of refusing one more key: a close after at least one
  refused key is also reported as `Authentication`, a close before any
  refusal as `Network`. Agent comments, key paths and socket paths are agent
  or user data: they never go into logs or failure messages.
- **Logs.** russh's agent client logs agent frames, key comments included,
  at debug level; the application caps the target `russh::keys::agent` at
  `info`, whatever the configured log level.
- **No forwarding.** The engine never requests agent forwarding, and the
  client handler rejects any agent-forward channel the server opens (russh's
  default would accept it). `docs/SECURITY.md` keeps "No agent forwarding".
- **SFTP** inherits agent authentication: it uses the authenticated SSH
  connection of its session.

## Consequences
- Keys never pass through the application; the agent signs.
- An older version of the application does not know `{"method":"agent"}`
  and skips such profiles when it loads the database; they come back with the
  new version. Exports containing agent profiles are refused by older
  versions in the same way.
- Tests run an in-process agent (`russh::keys::agent::server`) over an
  in-memory stream; no environment variable is changed.

## Risks
- Desktop launches on Linux (AppImage, some session managers) may not inherit
  `SSH_AUTH_SOCK`; the failure message says so.
- Pageant and the Windows pipe are built but not tested on Windows in CI.
