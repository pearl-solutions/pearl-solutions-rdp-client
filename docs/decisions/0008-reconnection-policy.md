# 0008 — Reconnection policy

- Date: 2026-12-01
- Status: accepted

## Decision
No automatic reconnection (SSH or RDP; FreeRDP auto-reconnect is disabled).
When the transport is lost the session becomes `Disconnected` and keeps its
view and terminal history; the user reconnects explicitly. Reconnect is only
allowed from `Disconnected` or `Failed`. Restarting the application never
reconnects sessions.

When the credentials were refused, reconnecting asks for new ones first, in
the same session. The dialog may open by itself, once per failure, over the
session shown; nothing is sent before the user submits it, and the session
never sends the refused secret again. A refusal is only known when the
protocol reports it: RDP without NLA checks the password on the remote logon
screen, after the connection (see `docs/SECURITY.md`).

## Consequences
No surprise traffic or authentication attempts; users click "Reconnect".
Each submitted dialog starts one connection, which limits account lockouts.
