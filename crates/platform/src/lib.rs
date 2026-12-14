//! Platform services that GPUI does not provide.
//!
//! [`clipboard_files`] reads and writes *file lists* on the system
//! clipboard (what a file manager puts there on "Copy"), which GPUI's
//! clipboard API (text and images only) cannot. It is used by RDP file
//! copy-paste (ADR 0013).
//!
//! Supported: Windows (`CF_HDROP`) and macOS (file URLs on the general
//! pasteboard). On other platforms (Linux) reading returns `None` and
//! writing returns `false`; files can still be dropped on a session.
//!
//! Every function must be called on the UI thread, which owns the system
//! clipboard in this application. Paths are never logged.
//!
//! [`window_cursor`] shows custom cursor images over a part of a window
//! (ADR 0019). Supported on Windows only; elsewhere the caller draws them.

pub mod clipboard_files;
pub mod window_cursor;
