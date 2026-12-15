# Security policy

## Reporting a vulnerability

Report vulnerabilities **privately** through GitHub's private vulnerability
reporting:

1. Open the repository's **Security** tab.
2. Choose **Report a vulnerability**
   (<https://github.com/pearl-solutions/pearl-solutions-rdp-client/security/advisories/new>).
3. Describe the issue and how to reproduce it.

Do not open a public issue, pull request or discussion with exploit details.
The report and its discussion stay private between you and the maintainers
until a fix is published.

Please include:

- the version (**About** dialog, **Copy details**) and the operating system;
- the protocol and the feature involved (SSH, SFTP, FTP/FTPS, RDP, updater,
  import/export...);
- the steps to reproduce, and what an attacker gains;
- a proof of concept if you have one.

Do not include real passwords, private keys, host names, addresses or
fingerprints of systems you do not own. Use test servers and throw-away
credentials.

## What happens next

The maintainers acknowledge the report in the advisory, work on a fix in a
private fork when needed, and publish the fix in a new release together with
the advisory. Response times are best effort: this is a small project without
a guaranteed schedule.

## Supported versions

Fixes are made on `main` and shipped in the next release. Only the latest
release receives security fixes; the built-in updater (ADR 0018) offers it.

## Scope

In scope: the application and its build and release pipeline in this
repository. The threat model, the security properties the application
promises and its known limitations are in
[`docs/SECURITY.md`](docs/SECURITY.md). A way around one of those properties
is a vulnerability; a limitation already listed there is not, but reports
that show a practical impact are still welcome.

Out of scope: vulnerabilities in third-party libraries (FreeRDP, OpenSSL,
russh...) that do not depend on how this application uses them. Report those
to their projects; tell us if this application needs an update because of
them.
