# 0017 — RDP clipboard, audio and graphics on for new profiles

- Date: 2026-12-05
- Status: accepted (product decision of the project owner)
- Amends: [0012](0012-rdp-redirections.md), [0013](0013-rdp-file-clipboard.md)

## Context
ADR 0012 and 0013 made the graphics pipeline, audio playback, the text
clipboard and file copy-paste opt-in: every new RDP profile had them off,
and users had to tick them in the editor. In practice they are expected in
almost every session, and copy-paste missing by default was reported as
the main friction.

## Decision
- A new RDP profile (the editor, `RdpOptions::default`) has the four
  options on: graphics pipeline, audio playback, text clipboard and file
  copy-paste. They stay visible in the editor under "Optional features" and
  can be turned off per profile.
- Existing profiles are not changed. Options missing from a stored profile
  (written before they existed) still load as off (`#[serde(default)]`).
- Imported profiles still never enable audio, clipboard or files
  (`RdpOptions::without_redirections`): an import file is untrusted input.
- Everything else from ADR 0012 and 0013 stays: drives, printers, smart
  cards, ports and microphone are always disabled (the gateway too, until
  ADR 0024 made it a profile setting); the channel
  policy check after FreeRDP loads its channels still refuses anything the
  profile did not request; the clipboard limits and formats are unchanged.

## Consequences
- With a new profile, any server the user connects to can read text and
  files copied locally once they are offered (when the session view gains
  focus), and can offer files and text to the local clipboard. Users who
  connect to untrusted servers should turn the clipboard off for those
  profiles. `docs/SECURITY.md` states this.
- The engine's own default (`RdpChannelOptions::default`) still opens no
  optional channel; only profile options open them.
