# 0024 — RD Gateway for RDP profiles

- Date: 2026-12-16
- Status: accepted (product decision of the project owner: a gateway per
  RDP profile; "Use the same credentials as the session" ticked by
  default; otherwise the gateway has its own user name in the profile and
  its own password in the OS credential store only; the gateway
  certificate is verified exactly like the RDP server's). Supersedes the
  "gateway always disabled" statements of ADR 0012 and ADR 0017.

## Context
Many companies reach their Windows machines only through a Remote Desktop
Gateway (RD Gateway, MS-TSGU over HTTPS, usually port 443). FreeRDP 3
implements the gateway transports; the engine forced `GatewayEnabled` off
(ADR 0012).

## Decision
- **Profile.** `RdpOptions::gateway: Option<RdpGateway>` with `host`,
  `port` (443 in the editor), `use_session_credentials` and `username`.
  The field is `#[serde(default)]` and left out of the JSON when absent:
  options stored or exported before it existed load as "no gateway", and
  profiles without a gateway stay readable by earlier versions. No SQL
  migration. Inside the gateway object every field is required and unknown
  fields are refused, so a file never gets a gateway setting it does not
  state. Validation: host name or IP literal without surrounding spaces,
  port 1–65535, user name of at most 256 printable characters, required
  when the gateway has its own credentials.
- **Credentials.** With the session's credentials (default), the session's
  user name, password and domain are handed to FreeRDP as the gateway's
  too. Otherwise the gateway uses its own user name (`user@domain` for a
  domain account; there is no separate gateway domain field) and the
  password saved under `profile:<id>:gateway-password`
  (`SecretKind::GatewayPassword`) in the OS credential store. The password
  is never in SQLite, exports or logs. It is deleted when the profile goes
  back to the session's credentials or drops its gateway, and with the
  profile; "Forget the saved secret" in the editor only forgets the
  session's secret.
- **Missing gateway credentials.** If no gateway password is saved, or
  FreeRDP asks for gateway credentials (`AuthenticateEx` with a `GW_AUTH_*`
  reason), the session fails with the new `FailureKind::GatewayCredentials`
  (in the first case before any network traffic). There is no prompt
  inside FreeRDP, and it is not offered as a credential retry: the
  session's prompt cannot fix it; the user edits the connection. For the
  same reason, the editor refuses to give a gateway its own credentials
  without a password, and duplicating a profile says that the gateway
  password is not copied.
- **Refused gateway credentials.** FreeRDP reports a gateway's HTTP
  401/403 as `FREERDP_ERROR_CONNECT_ACCESS_DENIED`. When the gateway has
  its own credentials, that error is a `GatewayCredentials` failure (no
  session-credential retry); the server's NLA can report the same code, so
  the message names both. With the session's credentials it stays an
  authentication failure, whose retry fixes both.
- **FreeRDP settings.** Only for a profile with a gateway:
  `GatewayEnabled`, `GatewayHostname`, `GatewayPort`, `GatewayUsageMethod
  = TSC_PROXY_MODE_DIRECT`, `GatewayBypassLocal = false`,
  `GatewayUseSameCredentials`, `GatewayUsername`, `GatewayPassword`,
  `GatewayDomain`. FreeRDP's own HTTP/RPC transport defaults are kept.
  Without a gateway, `GatewayEnabled` stays off as before.
- **Certificates.** The gateway's TLS certificate goes through
  `VerifyCertificateEx` like the server's (FreeRDP sets
  `VERIFY_CERT_FLAG_GATEWAY`). `IgnoreCertificate` and
  `AutoAcceptCertificate` stay off. The trust prompt says it is the RD
  Gateway's certificate and names the gateway host and port; an accepted
  certificate is remembered under the gateway host and port (protocol
  RDP, `x509`). A gateway certificate reported for a profile without a
  gateway is refused without asking.
- **Import and export.** The gateway settings travel in exports and
  archives; never a password in JSON. An encrypted archive with saved
  passwords also carries gateway passwords (`gateway_secrets`, written only
  when there is one, so that other archives stay readable by earlier
  versions); a gateway password is imported only for a profile whose
  gateway has its own credentials. Imported profiles keep the gateway as
  the file states it: an import never adds or changes one.

## Consequences and limits
- **Not verified against a real RD Gateway.** Only the settings mapping,
  the certificate routing, validation, storage, the credential store and
  the editor are tested (unit and UI tests, no network). HTTP, RPC and
  WebSocket transports, NTLM/Kerberos on the gateway, and gateway
  authentication errors have not been seen in practice.
- A wrong gateway password is recognised only by FreeRDP's
  `ACCESS_DENIED` code (from its source, not seen against a real gateway).
  Other gateway errors are reported as FreeRDP names them. A rejected
  gateway certificate is reported as the gateway's.
- With the session's credentials, the gateway receives the session's
  password: the gateway is a trusted party by design. An imported profile
  could point at any gateway, as it can point at any server; its
  certificate is verified before anything is sent.
- No gateway domain field, access token, Azure Virtual Desktop or
  smart-card gateway authentication.
