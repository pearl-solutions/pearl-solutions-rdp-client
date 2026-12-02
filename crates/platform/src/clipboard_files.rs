//! File lists on the system clipboard. See the crate documentation.

use std::path::{Path, PathBuf};

/// Largest number of paths read from the clipboard.
pub const MAX_CLIPBOARD_PATHS: usize = 4096;

/// Whether this platform can read and write file lists on the clipboard.
pub const fn is_supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// Absolute paths copied in the file manager, if the clipboard holds a
/// file list. Relative or empty paths are dropped; at most
/// [`MAX_CLIPBOARD_PATHS`] are returned (`None` when there are more).
pub fn read() -> Option<Vec<PathBuf>> {
    let paths = imp::read()?;
    sanitize(paths)
}

/// Puts `paths` (absolute) on the clipboard as a file list, so that they
/// can be pasted in the file manager. Returns `false` when the platform
/// does not support it or the clipboard could not be written.
pub fn write(paths: &[PathBuf]) -> bool {
    if paths.is_empty() || paths.len() > MAX_CLIPBOARD_PATHS || !paths.iter().all(|p| p.is_absolute()) {
        return false;
    }
    imp::write(paths)
}

fn sanitize(paths: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
    if paths.len() > MAX_CLIPBOARD_PATHS {
        return None;
    }
    let paths: Vec<PathBuf> = paths
        .into_iter()
        .filter(|p| p.is_absolute() && p.file_name().is_some())
        .collect();
    (!paths.is_empty()).then_some(paths)
}

/// Whether two path lists name the same items in the same order.
pub fn same_paths(a: &[PathBuf], b: &[PathBuf]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| Path::new(x) == Path::new(y))
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::ptr;

    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows_sys::Win32::UI::Shell::{DROPFILES, DragQueryFileW};

    /// `CF_HDROP` (`winuser.h`).
    const CF_HDROP: u32 = 15;

    /// Closes the clipboard when dropped.
    struct Open;

    impl Open {
        fn new() -> Option<Self> {
            // SAFETY: a null owner window is allowed; the clipboard is
            // closed by `Drop`.
            (unsafe { OpenClipboard(ptr::null_mut()) } != 0).then_some(Self)
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: the clipboard was opened by `Open::new`.
            unsafe { CloseClipboard() };
        }
    }

    pub(super) fn read() -> Option<Vec<PathBuf>> {
        // SAFETY: plain query without side effects.
        if unsafe { IsClipboardFormatAvailable(CF_HDROP) } == 0 {
            return None;
        }
        let _open = Open::new()?;
        // SAFETY: the clipboard is open; the handle belongs to it and stays
        // valid until it is closed (end of this function).
        let handle = unsafe { GetClipboardData(CF_HDROP) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` is an HDROP; index 0xFFFFFFFF returns the count.
        let count = unsafe { DragQueryFileW(handle, u32::MAX, ptr::null_mut(), 0) };
        if count as usize > super::MAX_CLIPBOARD_PATHS {
            return None;
        }
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            // SAFETY: valid HDROP and index; a null buffer returns the
            // length in characters, without the terminator.
            let len = unsafe { DragQueryFileW(handle, index, ptr::null_mut(), 0) };
            if len == 0 || len > 32_767 {
                continue;
            }
            let mut buffer = vec![0u16; len as usize + 1];
            // SAFETY: the buffer holds `len + 1` characters as declared.
            let copied = unsafe { DragQueryFileW(handle, index, buffer.as_mut_ptr(), len + 1) };
            buffer.truncate(copied as usize);
            paths.push(PathBuf::from(OsString::from_wide(&buffer)));
        }
        Some(paths)
    }

    pub(super) fn write(paths: &[PathBuf]) -> bool {
        // DROPFILES header followed by NUL-terminated UTF-16 paths and a
        // final NUL.
        let header = std::mem::size_of::<DROPFILES>();
        let mut units: Vec<u16> = Vec::new();
        for path in paths {
            units.extend(path.as_os_str().encode_wide());
            units.push(0);
        }
        units.push(0);
        let bytes = header + units.len() * 2;
        // SAFETY: plain allocation; freed below unless the clipboard takes
        // ownership.
        let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) };
        if memory.is_null() {
            return false;
        }
        // SAFETY: `memory` is a movable block of `bytes` bytes; it is
        // locked while written and unlocked before being handed over.
        unsafe {
            let base = GlobalLock(memory).cast::<u8>();
            if base.is_null() {
                GlobalFree(memory);
                return false;
            }
            let dropfiles = DROPFILES {
                pFiles: header as u32,
                pt: windows_sys::Win32::Foundation::POINT { x: 0, y: 0 },
                fNC: 0,
                fWide: 1,
            };
            ptr::write_unaligned(base.cast::<DROPFILES>(), dropfiles);
            ptr::copy_nonoverlapping(units.as_ptr().cast::<u8>(), base.add(header), units.len() * 2);
            GlobalUnlock(memory);
        }
        let Some(_open) = Open::new() else {
            // SAFETY: the block was not handed to the clipboard.
            unsafe { GlobalFree(memory) };
            return false;
        };
        // SAFETY: the clipboard is open. On success the system owns
        // `memory`; on failure it is still ours and is freed.
        unsafe {
            EmptyClipboard();
            if SetClipboardData(CF_HDROP, memory).is_null() {
                GlobalFree(memory);
                return false;
            }
        }
        true
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::path::PathBuf;

    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSString, NSURL};

    pub(super) fn read() -> Option<Vec<PathBuf>> {
        let pasteboard = NSPasteboard::generalPasteboard();
        let items = pasteboard.pasteboardItems()?;
        if items.count() > super::MAX_CLIPBOARD_PATHS {
            return None;
        }
        let mut paths = Vec::new();
        for item in items.iter() {
            // SAFETY: an immutable framework constant.
            let kind = unsafe { NSPasteboardTypeFileURL };
            let Some(text) = item.stringForType(kind) else {
                continue;
            };
            // Finder copies file reference URLs; `filePathURL` resolves
            // them to path URLs.
            let path = NSURL::URLWithString(&text)
                .and_then(|url| url.filePathURL())
                .and_then(|url| url.path());
            if let Some(path) = path {
                paths.push(PathBuf::from(path.to_string()));
            }
        }
        (!paths.is_empty()).then_some(paths)
    }

    pub(super) fn write(paths: &[PathBuf]) -> bool {
        let mut objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
            Vec::with_capacity(paths.len());
        for path in paths {
            let Some(text) = path.to_str() else {
                return false;
            };
            let url = NSURL::fileURLWithPath(&NSString::from_str(text));
            objects.push(ProtocolObject::from_retained(url));
        }
        let array = NSArray::from_retained_slice(&objects);
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        pasteboard.writeObjects(&array)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use std::path::PathBuf;

    pub(super) fn read() -> Option<Vec<PathBuf>> {
        None
    }

    pub(super) fn write(_paths: &[PathBuf]) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_absolute_named_paths_are_kept() {
        let root = std::env::temp_dir();
        let kept = root.join("tool.exe");
        let sanitized = sanitize(vec![PathBuf::from("relative.txt"), kept.clone(), PathBuf::new()]);
        assert_eq!(sanitized, Some(vec![kept]));
        assert_eq!(sanitize(vec![PathBuf::from("relative")]), None);
        assert_eq!(sanitize(Vec::new()), None);
        let too_many = vec![root.join("x"); MAX_CLIPBOARD_PATHS + 1];
        assert_eq!(sanitize(too_many), None);
    }

    #[test]
    fn invalid_lists_are_never_written() {
        assert!(!write(&[]));
        assert!(!write(&[PathBuf::from("relative.txt")]));
        let too_many = vec![std::env::temp_dir().join("x"); MAX_CLIPBOARD_PATHS + 1];
        assert!(!write(&too_many));
    }

    #[test]
    fn path_lists_are_compared_in_order() {
        let a = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let b = vec![PathBuf::from("/b"), PathBuf::from("/a")];
        assert!(same_paths(&a, &a.clone()));
        assert!(!same_paths(&a, &b));
        assert!(!same_paths(&a, &a[..1]));
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn unsupported_platforms_read_nothing() {
        assert!(!is_supported());
        assert_eq!(read(), None);
        assert!(!write(&[std::env::temp_dir().join("a")]));
    }
}
