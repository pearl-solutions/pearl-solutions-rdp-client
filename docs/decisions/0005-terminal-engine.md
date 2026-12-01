# 0005 — Terminal engine

- Date: 2026-12-01
- Status: accepted

## Decision
`alacritty_terminal` 0.26 (grid, VT parser, selection, scrollback) wrapped by
`terminal-engine`, which exposes snapshots for rendering, key/paste encoding,
and bounded side effects. OSC 52 is disabled. No home-grown ANSI parser.

## Consequences
Robust VT behaviour; the UI paints styled runs on a fixed grid (wide characters
are isolated to keep alignment). IME composition is not supported in the
terminal view yet.
