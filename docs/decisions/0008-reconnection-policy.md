# 0008 — Reconnection policy

- Date: 2026-12-01
- Status: accepted

## Decision
No automatic reconnection (SSH or RDP; FreeRDP auto-reconnect is disabled).
When the transport is lost the session becomes `Disconnected` and keeps its
view and terminal history; the user reconnects explicitly. Reconnect is only
allowed from `Disconnected` or `Failed`. Restarting the application never
reconnects sessions.

## Consequences
No surprise traffic or authentication attempts; users click "Reconnect".
