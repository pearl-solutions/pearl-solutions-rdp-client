//! Remote desktop view: displays the shared frame buffer (scaled to fit)
//! and forwards keyboard and mouse input.
//!
//! The view also reports its size in device pixels; the engine asks the
//! server to match it (dynamic resolution) when the server supports it.
//! Otherwise the remote desktop keeps its size and is scaled down to fit.
//!
//! A texture is rebuilt only when the frame changed *and* the view is
//! rendered; the previous texture is released explicitly so the GPU atlas
//! does not grow.
//!
//! The mouse cursor over the remote image is the one the server chose (ADR
//! 0019). On Windows it is a native cursor, shown by `platform`'s
//! [`WindowCursor`] without any redraw. On Linux the local cursor is hidden
//! over the image and the remote one is painted at the pointer, which needs
//! a redraw for each mouse move (only while such a cursor is shown). On macOS
//! the local arrow stays: GPUI cannot keep it hidden there. Nothing changes
//! outside the image or under anything drawn above it.
//!
//! Clipboard sharing (opt-in per profile, ADR 0012) runs on the UI thread,
//! which owns the system clipboard:
//! * remote → local: text copied on the server is written to the local
//!   clipboard when this view renders while it has focus in the active
//!   window (it waits in the session manager otherwise);
//! * local → remote: when the view gains focus in the active window, the
//!   local clipboard text is offered to the server if it changed since the
//!   last exchange. That local copy is the most recent one, so remote text
//!   received meanwhile is then discarded. The local clipboard is never read
//!   for sessions that do not share it.
//!
//! File copy-paste (opt-in per profile, ADR 0013), also on the UI thread:
//! * local → remote: files dropped on the view, or a file list copied in
//!   the file manager (read when the view gains focus, like text, on
//!   platforms whose clipboard supports it), are offered to the server;
//!   the user pastes them in the session. A banner confirms it.
//! * remote → local: when files are copied in the session, a banner offers
//!   to save them in the Downloads folder (never overwriting anything).
//!   Once saved, they are also put on the local clipboard where supported,
//!   so they can be pasted in the file manager.
//!
//! Clipboard contents and file names are never logged.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use application::Services;
use domain::SessionId;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, ContentMask, Context, Corners, CursorStyle, DispatchPhase,
    ExternalPaths, FocusHandle, Focusable, Hitbox, HitboxBehavior, KeyDownEvent, KeyUpEvent, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    RenderImage, ScrollDelta, ScrollWheelEvent, SharedString, Subscription, WeakEntity, Window, WindowId,
    canvas, div, fill, point, prelude::*, px, size,
};
use platform::clipboard_files;
use platform::window_cursor::{CursorShape, DeviceRect, NativeCursor, WindowCursor};
use protocol_api::{
    ClipboardText, CursorImage, DisplaySize, EngineCommand, FileNotice, FileProgress,
    MouseButton as RdpButton, RdpInput, RemoteCursor, RemoteFilesSummary, RenderSignal, SharedFrame,
};
use rdp_engine::keymap::scancode_for_key;

use crate::i18n::{t, tf, tn};
use crate::sftp_panel::human_size;
use crate::theme;
use crate::widgets::small_button;

/// How long a confirmation stays over the remote desktop.
const BANNER_TIMEOUT: Duration = Duration::from_secs(8);

/// A message about files shown over the remote desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileBanner {
    pub(crate) text: String,
    pub(crate) error: bool,
    /// Hidden automatically after [`BANNER_TIMEOUT`].
    pub(crate) auto_hide: bool,
}

/// "a.txt", "a.txt and b.txt", "a.txt, b.txt and 3 more".
fn name_list(names: &[String]) -> String {
    match names {
        [] => t("nothing").to_owned(),
        [one] => tf("“{name}”", &[("name", one)]),
        [a, b] => tf("“{a}” and “{b}”", &[("a", a), ("b", b)]),
        [a, b, rest @ ..] => tn(
            "“{a}”, “{b}” and {count} more",
            "“{a}”, “{b}” and {count} more",
            rest.len(),
            &[("a", a), ("b", b)],
        ),
    }
}

fn file_name_list(paths: &[PathBuf]) -> String {
    let names: Vec<String> = paths
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    name_list(&names)
}

/// Text of the banner that offers to save the server's files.
fn remote_files_text(summary: &RemoteFilesSummary) -> String {
    let size = summary
        .total_bytes
        .map(|b| format!(" ({})", human_size(b)))
        .unwrap_or_default();
    tf(
        "Copied on the remote computer: {names}{size}",
        &[("names", &name_list(&summary.names)), ("size", &size)],
    )
}

/// Text of the banner shown while the server's files are saved.
fn progress_text(progress: &FileProgress) -> String {
    let percent = if progress.bytes_total > 0 {
        format!(
            " · {}%",
            (u128::from(progress.bytes_done) * 100 / u128::from(progress.bytes_total)).min(100)
        )
    } else {
        String::new()
    };
    tf(
        "Saving files from the remote computer… {done}/{total} files{percent}",
        &[
            ("done", &progress.files_done),
            ("total", &progress.files_total),
            ("percent", &percent),
        ],
    )
}

/// Banner for an outcome reported by the engine. `on_clipboard` tells
/// whether saved files were also put on the local clipboard.
fn notice_banner(notice: &FileNotice, folder: &Path, on_clipboard: bool) -> FileBanner {
    let folder = folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder.display().to_string());
    match notice {
        FileNotice::Offered { files, bytes } => FileBanner {
            text: tn(
                "{count} file ({size}) ready: paste it in the remote session (Ctrl+V).",
                "{count} files ({size}) ready: paste them in the remote session (Ctrl+V).",
                *files,
                &[("size", &human_size(*bytes))],
            ),
            error: false,
            auto_hide: true,
        },
        FileNotice::OfferRejected(reason) => FileBanner {
            text: tf("Cannot copy the files: {reason}.", &[("reason", reason)]),
            error: true,
            auto_hide: false,
        },
        FileNotice::Saved { saved, files, bytes } => FileBanner {
            text: tn(
                "Saved in {folder}: {names} ({count} file, {size}).{also}",
                "Saved in {folder}: {names} ({count} files, {size}).{also}",
                *files,
                &[
                    ("folder", &folder),
                    ("names", &file_name_list(saved)),
                    ("size", &human_size(*bytes)),
                    (
                        "also",
                        &if on_clipboard {
                            t(" Also copied here: paste them anywhere (Ctrl+V).")
                        } else {
                            ""
                        },
                    ),
                ],
            ),
            error: false,
            auto_hide: !on_clipboard,
        },
        FileNotice::SaveFailed {
            reason,
            saved,
            cancelled,
        } => {
            let kept = if saved.is_empty() {
                String::new()
            } else {
                tf(
                    " Kept in {folder}: {names}.",
                    &[("folder", &folder), ("names", &file_name_list(saved))],
                )
            };
            FileBanner {
                text: if *cancelled {
                    tf("Copy cancelled.{kept}", &[("kept", &kept)])
                } else {
                    tf(
                        "Could not save the files: {reason}.{kept}",
                        &[("reason", reason), ("kept", &kept)],
                    )
                },
                error: !*cancelled,
                auto_hide: false,
            }
        }
    }
}

/// Remote desktop view of one RDP session.
pub struct RdpView {
    session: SessionId,
    frame: SharedFrame,
    signal: Arc<RenderSignal>,
    services: Services,
    focus_handle: FocusHandle,
    image: Option<Arc<RenderImage>>,
    image_generation: u64,
    frame_size: (u32, u32),
    target: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// View size last sent to the engine of the current connection.
    requested_size: Rc<Cell<Option<DisplaySize>>>,
    /// Number of the connection last seen on the shared frame.
    connection: u64,
    /// Remote cursor last applied.
    cursor: RemoteCursor,
    /// Where the remote cursor is shown, set up with the first one.
    cursor_output: Option<CursorOutput>,
    /// Image of the remote cursor when it is painted.
    cursor_image: Option<Arc<RenderImage>>,
    /// False once the pointer left the window (painted cursor only).
    pointer_inside: Rc<Cell<bool>>,
    /// Modifier keys held on the server, as last sent.
    modifiers: Modifiers,
    scancode_keys: HashSet<String>,
    /// Mouse buttons held on the server.
    pressed_buttons: Vec<RdpButton>,
    was_focused: bool,
    /// Window whose activation and focus changes are observed.
    watched_window: Option<WindowId>,
    window_subscriptions: Vec<Subscription>,
    /// Focused in the active window at the previous render.
    was_active: bool,
    /// Connection number that last shared its clipboard with this view.
    sharing_connection: Option<u64>,
    /// The view became active and the local clipboard was not checked yet
    /// (e.g. it got focus while the session was still connecting).
    local_check_pending: bool,
    /// Last text exchanged with the server, in local form: not offered back
    /// (no echo) and not offered twice.
    last_clipboard: Option<String>,
    /// Last local file list offered to the server or written to the local
    /// clipboard: not offered (again) when the view gains focus.
    last_files: Option<Vec<PathBuf>>,
    /// Server clipboard files last seen.
    seen_remote: Option<RemoteFilesSummary>,
    /// Server clipboard files whose banner the user dismissed (or saved).
    dismissed_remote: Option<RemoteFilesSummary>,
    /// Message about files shown over the desktop.
    pub(crate) file_banner: Option<FileBanner>,
    banner_generation: u64,
}

/// How the remote cursor is shown in the window that displays the view.
struct CursorOutput {
    window: WindowId,
    /// Native cursor. `None`: not supported here, the cursor is painted.
    native: Option<Rc<WindowCursor>>,
}

/// Attaches a native cursor to the window, where supported.
fn attach_native_cursor(window: &Window) -> Option<Rc<WindowCursor>> {
    // GPUI's test windows have no platform handle (asking for it panics).
    if cfg!(test) {
        return None;
    }
    WindowCursor::attach(window).map(Rc::new)
}

/// Shape of a native cursor. An image the system refuses is shown as the
/// normal arrow.
fn native_shape(cursor: &RemoteCursor) -> CursorShape {
    match cursor {
        RemoteCursor::Default => CursorShape::Default,
        RemoteCursor::Hidden => CursorShape::Hidden,
        RemoteCursor::Image(image) => {
            NativeCursor::from_bgra(image.width(), image.height(), image.hotspot(), image.pixels())
                .map_or(CursorShape::Default, |native| CursorShape::Image(Rc::new(native)))
        }
    }
}

/// Texture of a painted cursor (GPUI uses straight-alpha BGRA).
fn painted_image(cursor: &RemoteCursor) -> Option<Arc<RenderImage>> {
    let RemoteCursor::Image(image) = cursor else {
        return None;
    };
    let buffer = image::RgbaImage::from_raw(image.width(), image.height(), image.pixels().to_vec())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// Where to paint a cursor whose hotspot is at `pointer`, scaled like the
/// remote image shown in `target`.
fn painted_cursor_bounds(
    pointer: gpui::Point<Pixels>,
    image: &CursorImage,
    target: Bounds<Pixels>,
    (frame_width, _): (u32, u32),
) -> Bounds<Pixels> {
    // `fit` keeps the proportions: one scale for both directions.
    let scale = target.size.width / px(frame_width.max(1) as f32);
    let scaled = |pixels: u32| px(pixels as f32 * scale);
    let (x, y) = image.hotspot();
    Bounds::new(
        point(pointer.x - scaled(x), pointer.y - scaled(y)),
        size(scaled(image.width()), scaled(image.height())),
    )
}

/// `bounds` in device pixels, as the window system counts them.
fn device_rect(bounds: Bounds<Pixels>, scale_factor: f32) -> DeviceRect {
    let device = |value: Pixels| (f32::from(value) * scale_factor).round() as i32;
    DeviceRect {
        left: device(bounds.left()),
        top: device(bounds.top()),
        right: device(bounds.right()),
        bottom: device(bounds.bottom()),
    }
}

/// Whether the pointer is over the remote image and shows its cursor: not
/// while something is drawn above, nor during a local drag and drop.
fn shows_remote_cursor(hitbox: &Hitbox, window: &Window, cx: &App) -> bool {
    hitbox.is_hovered(window) && !cx.has_active_drag()
}

/// Remote cursor as needed to draw one frame of the view.
enum CursorFrame {
    /// The normal arrow.
    Local,
    Native(Rc<WindowCursor>),
    Painted {
        image: Option<(Arc<CursorImage>, Arc<RenderImage>)>,
        pointer_inside: Rc<Cell<bool>>,
        view: WeakEntity<RdpView>,
    },
}

impl CursorFrame {
    /// Shows the cursor over the remote image drawn in `target`, inside the
    /// view's `bounds`. Called in the paint phase, after the image.
    fn paint(
        self,
        bounds: Bounds<Pixels>,
        target: Bounds<Pixels>,
        frame_size: (u32, u32),
        hitbox: Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        match self {
            CursorFrame::Local => {}
            CursorFrame::Native(native) => {
                // The listener owns the area: when the next frame does not
                // draw this view (other tab, session closed), GPUI drops
                // the listener and the area disappears with it.
                let area = native.cover(
                    device_rect(target, window.scale_factor()),
                    shows_remote_cursor(&hitbox, window, cx),
                );
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        area.set_active(shows_remote_cursor(&hitbox, window, cx));
                    }
                });
            }
            CursorFrame::Painted {
                image,
                pointer_inside,
                view,
            } => {
                window.set_cursor_style(CursorStyle::None, &hitbox);
                let Some((cursor, image)) = image else {
                    return;
                };
                let shown = pointer_inside.get()
                    && window.is_window_hovered()
                    && shows_remote_cursor(&hitbox, window, cx);
                if shown {
                    let at = painted_cursor_bounds(window.mouse_position(), &cursor, target, frame_size);
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        let _ = window.paint_image(at, Corners::default(), image, 0, false);
                    });
                }
                // Follow the pointer, and erase the cursor when it leaves.
                let redraw = {
                    let view = view.clone();
                    move |cx: &mut App| {
                        let _ = view.update(cx, |_, cx| cx.notify());
                    }
                };
                window.on_mouse_event({
                    let (pointer_inside, redraw) = (Rc::clone(&pointer_inside), redraw.clone());
                    move |_: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture {
                            pointer_inside.set(true);
                            if shown || shows_remote_cursor(&hitbox, window, cx) {
                                redraw(cx);
                            }
                        }
                    }
                });
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        pointer_inside.set(false);
                        redraw(cx);
                    }
                });
            }
        }
    }
}

/// Remote clipboard text in the local platform's convention: Windows keeps
/// CRLF, other platforms use LF.
fn local_clipboard_text(remote: String, windows: bool) -> String {
    if windows || !remote.contains("\r\n") {
        remote
    } else {
        remote.replace("\r\n", "\n")
    }
}

/// Whether a local file list must be offered: it differs from the one last
/// offered or written.
fn files_offer(paths: &[PathBuf], last: Option<&[PathBuf]>) -> bool {
    !paths.is_empty() && last.is_none_or(|last| !clipboard_files::same_paths(paths, last))
}

/// Local clipboard text to offer, unless it is what was last exchanged or
/// cannot be shared (empty or too large).
fn clipboard_offer(local: Option<String>, last: Option<&str>) -> Option<(String, ClipboardText)> {
    let local = local?;
    if last == Some(local.as_str()) {
        return None;
    }
    let text = ClipboardText::new(local.as_str())?;
    Some((local, text))
}

impl RdpView {
    /// Creates the view.
    pub fn new(
        session: SessionId,
        frame: SharedFrame,
        signal: Arc<RenderSignal>,
        services: Services,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            session,
            frame,
            signal,
            services,
            focus_handle: cx.focus_handle(),
            image: None,
            image_generation: 0,
            frame_size: (0, 0),
            target: Rc::new(Cell::new(None)),
            requested_size: Rc::new(Cell::new(None)),
            connection: 0,
            cursor: RemoteCursor::Default,
            cursor_output: None,
            cursor_image: None,
            pointer_inside: Rc::new(Cell::new(true)),
            modifiers: Modifiers::default(),
            scancode_keys: HashSet::new(),
            pressed_buttons: Vec::new(),
            was_focused: false,
            watched_window: None,
            window_subscriptions: Vec::new(),
            was_active: false,
            sharing_connection: None,
            local_check_pending: false,
            last_clipboard: None,
            last_files: None,
            seen_remote: None,
            dismissed_remote: None,
            file_banner: None,
            banner_generation: 0,
        }
    }

    /// Shows a message about files (replacing the previous one).
    pub(crate) fn show_banner(&mut self, banner: FileBanner, cx: &mut Context<Self>) {
        self.banner_generation += 1;
        let generation = self.banner_generation;
        let auto_hide = banner.auto_hide;
        self.file_banner = Some(banner);
        if auto_hide {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(BANNER_TIMEOUT).await;
                let _ = this.update(cx, |view, cx| {
                    if view.banner_generation == generation {
                        view.file_banner = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Files dropped on the view: offered to the server when file
    /// copy-paste is on.
    pub(crate) fn drop_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let sessions = self.services.sessions();
        if sessions.file_clipboard(self.session).is_none() {
            let text = if sessions.clipboard_sharing(self.session).is_some()
                || sessions
                    .snapshot(self.session)
                    .is_some_and(|s| s.status.is_active())
            {
                t(
                    "Turn on “Copy and paste files” in this connection's settings to copy files to the remote computer.",
                )
            } else {
                t("Connect the session to copy files to the remote computer.")
            };
            self.show_banner(
                FileBanner {
                    text: text.to_owned(),
                    error: true,
                    auto_hide: true,
                },
                cx,
            );
            return;
        }
        if sessions
            .send(
                self.session,
                EngineCommand::Rdp(RdpInput::LocalFiles(paths.to_vec())),
            )
            .is_ok()
        {
            // The dropped files are now the newest copy: what the local
            // clipboard holds is not offered over them at the next focus.
            self.last_files = clipboard_files::read();
            self.last_clipboard = cx.read_from_clipboard().and_then(|item| item.text());
            self.local_check_pending = false;
        }
    }

    /// Saves the server's clipboard files in the Downloads folder.
    pub(crate) fn save_remote_files(&mut self, cx: &mut Context<Self>) {
        let folder = self.services.downloads_dir().to_path_buf();
        let sent = self.services.sessions().send(
            self.session,
            EngineCommand::Rdp(RdpInput::SaveRemoteFiles(folder)),
        );
        if sent.is_ok() {
            self.dismissed_remote = self.seen_remote.clone();
            self.file_banner = None;
        }
        cx.notify();
    }

    /// Applies file notices and tracks the server's clipboard files.
    fn sync_files(&mut self, cx: &mut Context<Self>) {
        let sessions = self.services.sessions().clone();
        for notice in sessions.take_file_notices(self.session) {
            let mut on_clipboard = false;
            if let FileNotice::Saved { saved, .. } = &notice
                && clipboard_files::write(saved)
            {
                on_clipboard = true;
                // Written by us: not offered back to the server.
                self.last_files = Some(saved.clone());
            }
            let banner = notice_banner(&notice, self.services.downloads_dir(), on_clipboard);
            self.show_banner(banner, cx);
        }
        let remote = sessions.file_clipboard(self.session).and_then(|s| s.remote);
        if remote != self.seen_remote {
            if remote.is_some() {
                // The server owns the clipboard now: local files copied
                // before may be offered again.
                self.last_files = None;
            }
            self.seen_remote = remote;
        }
    }

    /// The banner shown over the desktop, if any: copy in progress, then
    /// the latest message, then the server's files waiting to be saved.
    fn render_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let status = self.services.sessions().file_clipboard(self.session);
        let progress = status.as_ref().and_then(|s| s.progress);
        let (text, error, save, cancel, dismiss) = if let Some(progress) = progress {
            (progress_text(&progress), false, false, true, false)
        } else if let Some(banner) = &self.file_banner {
            (banner.text.clone(), banner.error, false, false, true)
        } else {
            let remote = self
                .seen_remote
                .as_ref()
                .filter(|r| self.dismissed_remote.as_ref() != Some(*r))?;
            (remote_files_text(remote), false, true, false, true)
        };
        let mut row = div()
            .id("rdp-file-banner")
            .occlude()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .max_w(px(720.0))
            .px_3()
            .py(px(6.0))
            .rounded_md()
            .bg(if error {
                theme::danger_soft()
            } else {
                theme::surface()
            })
            .border_1()
            .border_color(if error { theme::danger() } else { theme::accent() })
            .shadow_lg()
            .text_sm()
            .text_color(theme::text())
            .child(div().min_w(px(0.0)).child(text));
        if save {
            row = row.child(
                small_button("rdp-files-save", t("Save to Downloads"))
                    .flex_none()
                    .on_click(cx.listener(|this, _, _, cx| this.save_remote_files(cx))),
            );
        }
        if cancel {
            row = row.child(
                small_button("rdp-files-cancel", t("Cancel"))
                    .flex_none()
                    .on_click(cx.listener(|this, _, _, cx| {
                        let _ = this
                            .services
                            .sessions()
                            .send(this.session, EngineCommand::Rdp(RdpInput::CancelFileTransfer));
                        cx.notify();
                    })),
            );
        }
        if dismiss {
            row = row.child(
                div()
                    .id("rdp-files-dismiss")
                    .flex_none()
                    .px_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .text_color(theme::muted())
                    .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
                    .child("×")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.file_banner.take().is_none() {
                            this.dismissed_remote = this.seen_remote.clone();
                        }
                        cx.notify();
                    })),
            );
        }
        Some(
            div()
                .absolute()
                .top_2()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .px_4()
                .child(row)
                .into_any_element(),
        )
    }

    /// Exchanges clipboard text with the server (see the module
    /// documentation). `active` means focused in the active window.
    fn sync_clipboard(&mut self, active: bool, cx: &mut Context<Self>) {
        let sessions = self.services.sessions();
        let Some(connection) = sessions.clipboard_sharing(self.session) else {
            self.was_active = active;
            return;
        };
        if self.sharing_connection != Some(connection) {
            // A new connection (first connect or explicit reconnect):
            // nothing has been exchanged with it yet.
            self.sharing_connection = Some(connection);
            self.last_clipboard = None;
            self.last_files = None;
            self.seen_remote = None;
            self.dismissed_remote = None;
            self.local_check_pending = true;
        }
        if active && !self.was_active {
            self.local_check_pending = true;
        }
        self.was_active = active;
        if !active {
            return;
        }
        if self.local_check_pending {
            self.local_check_pending = false;
            // A file list copied in the file manager (when file copy-paste
            // is on and the platform exposes it) takes precedence over text.
            let local_files = sessions
                .file_clipboard(self.session)
                .and_then(|_| clipboard_files::read());
            if let Some(paths) = local_files {
                if files_offer(&paths, self.last_files.as_deref()) {
                    let _ = sessions.take_remote_clipboard(self.session);
                    if sessions
                        .send(
                            self.session,
                            EngineCommand::Rdp(RdpInput::LocalFiles(paths.clone())),
                        )
                        .is_ok()
                    {
                        self.last_files = Some(paths);
                    }
                    return;
                }
            } else {
                let local = cx.read_from_clipboard().and_then(|item| item.text());
                if let Some((local, text)) = clipboard_offer(local, self.last_clipboard.as_deref()) {
                    // Copied here while the session was in the background:
                    // newer than anything the server sent meanwhile.
                    let _ = sessions.take_remote_clipboard(self.session);
                    if sessions
                        .send(self.session, EngineCommand::Rdp(RdpInput::LocalClipboard(text)))
                        .is_ok()
                    {
                        self.last_clipboard = Some(local);
                        self.last_files = None;
                    }
                    return;
                }
            }
        }
        if let Some(remote) = sessions.take_remote_clipboard(self.session) {
            let text = local_clipboard_text(remote.into_string(), cfg!(windows));
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            self.last_clipboard = Some(text);
            self.last_files = None;
        }
    }

    fn send(&self, input: RdpInput) {
        let _ = self
            .services
            .sessions()
            .send(self.session, EngineCommand::Rdp(input));
    }

    /// Releases every key and button on the remote side.
    pub fn release_all(&mut self) {
        self.scancode_keys.clear();
        self.modifiers = Modifiers::default();
        self.send(RdpInput::ReleaseAll);
    }

    /// Modifier keys held on the server, as last sent.
    #[cfg(test)]
    pub(crate) fn held_modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// Releases the keys held on the server when the window is deactivated
    /// while the view has focus, or when the view loses focus: the key-up
    /// of a key held at that moment (Alt+Tab, Ctrl+Tab...) goes to another
    /// window or view, and the server would keep the key pressed (Alt+click
    /// in a remote browser then downloads the link).
    fn watch_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = window.window_handle().window_id();
        if self.watched_window == Some(id) {
            return;
        }
        self.watched_window = Some(id);
        self.window_subscriptions = vec![
            cx.observe_window_activation(window, |this, window, _| {
                if !window.is_window_active() && this.focus_handle.is_focused(window) {
                    this.release_all();
                }
            }),
            cx.on_blur(&self.focus_handle, window, |this, _, _| this.release_all()),
        ];
    }

    /// Presses or releases modifier keys on the server so that they match
    /// `local`, the modifiers held on this machine. Called with the
    /// modifiers of every key, button and wheel event as well, which
    /// corrects a modifier change the view did not receive.
    fn sync_modifiers(&mut self, local: Modifiers) {
        for (name, down) in modifier_transitions(self.modifiers, local) {
            if let Some(code) = scancode_for_key(name) {
                self.send(RdpInput::Key {
                    scancode: code.code,
                    extended: code.extended,
                    down,
                });
            }
        }
        self.modifiers = local;
    }

    fn update_image(&mut self, window: &mut Window) {
        self.signal.clear();
        let frame = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        if frame.is_empty() || frame.generation() == self.image_generation {
            return;
        }
        let (width, height) = (frame.width(), frame.height());
        // The frame is BGRA, which is the layout GPUI expects in
        // RenderImage buffers; it is copied once per rendered change.
        let Some(buffer) = image::RgbaImage::from_raw(width, height, frame.data().to_vec()) else {
            return;
        };
        self.image_generation = frame.generation();
        self.frame_size = (width, height);
        drop(frame);
        let new_image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        if let Some(old) = self.image.replace(new_image) {
            let _ = window.drop_image(old);
        }
    }

    /// Applies what the engine published besides the image: the cursor, and
    /// a new connection (the previous engine took the view size with it, so
    /// it must be sent again). Called after `update_image`, which clears the
    /// signal first.
    fn sync_frame_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (connection, cursor) = {
            let frame = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
            (frame.connection(), frame.cursor().clone())
        };
        if self.connection != connection {
            self.connection = connection;
            self.requested_size.set(None);
        }

        let id = window.window_handle().window_id();
        let mut changed = self.cursor != cursor;
        self.cursor = cursor;
        // The tab moved to another window: leave the previous one.
        if self.cursor_output.as_ref().is_some_and(|o| o.window != id) {
            self.cursor_output = None;
            changed = true;
        }
        if self.cursor_output.is_none() && self.cursor != RemoteCursor::Default {
            self.cursor_output = Some(CursorOutput {
                window: id,
                native: attach_native_cursor(window),
            });
            changed = true;
        }
        if !changed {
            return;
        }
        let native = self.cursor_output.as_ref().and_then(|o| o.native.as_ref());
        let image = match native {
            Some(native) => {
                native.set_shape(native_shape(&self.cursor));
                None
            }
            None => painted_image(&self.cursor),
        };
        if let Some(old) = std::mem::replace(&mut self.cursor_image, image) {
            cx.drop_image(old, Some(window));
        }
    }

    fn cursor_frame(&self, cx: &mut Context<Self>) -> CursorFrame {
        if let Some(native) = self.cursor_output.as_ref().and_then(|o| o.native.as_ref()) {
            return CursorFrame::Native(Rc::clone(native));
        }
        if cfg!(target_os = "macos") {
            // `CursorStyle::None` only hides the arrow until the mouse moves
            // there: both cursors would be visible.
            return CursorFrame::Local;
        }
        let image = match &self.cursor {
            RemoteCursor::Default => return CursorFrame::Local,
            RemoteCursor::Hidden => None,
            RemoteCursor::Image(image) => self
                .cursor_image
                .clone()
                .map(|painted| (Arc::clone(image), painted)),
        };
        CursorFrame::Painted {
            image,
            pointer_inside: Rc::clone(&self.pointer_inside),
            view: cx.weak_entity(),
        }
    }

    fn remote_point(&self, position: gpui::Point<Pixels>) -> Option<(u16, u16)> {
        let target = self.target.get()?;
        let (fw, fh) = self.frame_size;
        if fw == 0 || fh == 0 || target.size.width <= px(0.0) || target.size.height <= px(0.0) {
            return None;
        }
        let rx = (position.x - target.left()) / target.size.width;
        let ry = (position.y - target.top()) / target.size.height;
        let x = (rx.clamp(0.0, 1.0) * (fw.saturating_sub(1)) as f32).round();
        let y = (ry.clamp(0.0, 1.0) * (fh.saturating_sub(1)) as f32).round();
        Some((x as u16, y as u16))
    }

    fn button(button: MouseButton) -> Option<RdpButton> {
        match button {
            MouseButton::Left => Some(RdpButton::Left),
            MouseButton::Right => Some(RdpButton::Right),
            MouseButton::Middle => Some(RdpButton::Middle),
            _ => None,
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, _: &mut Context<Self>) {
        window.focus(&self.focus_handle);
        self.sync_modifiers(event.modifiers);
        if let (Some(button), Some((x, y))) = (Self::button(event.button), self.remote_point(event.position))
        {
            if !self.pressed_buttons.contains(&button) {
                self.pressed_buttons.push(button);
            }
            self.send(RdpInput::MouseButton {
                button,
                down: true,
                x,
                y,
            });
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.sync_modifiers(event.modifiers);
        if let (Some(button), Some((x, y))) = (Self::button(event.button), self.remote_point(event.position))
        {
            self.pressed_buttons.retain(|b| *b != button);
            self.send(RdpInput::MouseButton {
                button,
                down: false,
                x,
                y,
            });
        }
    }

    /// A button pressed on the remote desktop is released there even when
    /// the pointer is now over something else (notice, dialog, sidebar) or
    /// outside the window: the drag would go on without any button held.
    fn on_mouse_up_out(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if Self::button(event.button).is_some_and(|b| self.pressed_buttons.contains(&b)) {
            self.on_mouse_up(event, window, cx);
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, _: &mut Context<Self>) {
        if let Some((x, y)) = self.remote_point(event.position) {
            self.send(RdpInput::MouseMove { x, y });
        }
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, _: &mut Window, _: &mut Context<Self>) {
        let Some((x, y)) = self.remote_point(event.position) else {
            return;
        };
        self.sync_modifiers(event.modifiers);
        let (dx, dy) = match event.delta {
            ScrollDelta::Lines(d) => (d.x * 120.0, d.y * 120.0),
            ScrollDelta::Pixels(d) => (f32::from(d.x) * 4.0, f32::from(d.y) * 4.0),
        };
        for (delta, horizontal) in [(dy, false), (dx, true)] {
            let delta = delta.round().clamp(-255.0, 255.0) as i16;
            if delta != 0 {
                self.send(RdpInput::Wheel {
                    delta,
                    horizontal,
                    x,
                    y,
                });
            }
        }
    }

    fn on_modifiers_changed(&mut self, event: &ModifiersChangedEvent, _: &mut Window, _: &mut Context<Self>) {
        self.sync_modifiers(event.modifiers);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        self.sync_modifiers(keystroke.modifiers);
        let m = &keystroke.modifiers;
        let named = keystroke.key.chars().count() > 1;
        let use_scancode = named || m.control || m.alt || m.platform || keystroke.key_char.is_none();
        if use_scancode {
            if let Some(code) = scancode_for_key(&keystroke.key) {
                self.scancode_keys.insert(keystroke.key.clone());
                self.send(RdpInput::Key {
                    scancode: code.code,
                    extended: code.extended,
                    down: true,
                });
            }
        } else if let Some(text) = &keystroke.key_char {
            // Layout-independent text input.
            for unit in text.encode_utf16() {
                self.send(RdpInput::Unicode {
                    code: unit,
                    down: true,
                });
                self.send(RdpInput::Unicode {
                    code: unit,
                    down: false,
                });
            }
        }
        cx.stop_propagation();
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.sync_modifiers(event.keystroke.modifiers);
        if self.scancode_keys.remove(&event.keystroke.key)
            && let Some(code) = scancode_for_key(&event.keystroke.key)
        {
            self.send(RdpInput::Key {
                scancode: code.code,
                extended: code.extended,
                down: false,
            });
        }
        cx.stop_propagation();
    }
}

impl Focusable for RdpView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Modifier keys to press (`true`) or release (`false`) on the server to go
/// from `held` (held on the server) to `local` (held on this machine), as
/// key names for [`scancode_for_key`].
fn modifier_transitions(held: Modifiers, local: Modifiers) -> Vec<(&'static str, bool)> {
    [
        (held.shift, local.shift, "shift"),
        (held.control, local.control, "control"),
        (held.alt, local.alt, "alt"),
        (held.platform, local.platform, "platform"),
    ]
    .into_iter()
    .filter(|(was, is, _)| was != is)
    .map(|(_, is, name)| (name, is))
    .collect()
}

/// Remote desktop size matching a view of `bounds` on a display with the
/// given scale factor (device pixels, scale factor in percent).
fn display_size_for(bounds: Bounds<Pixels>, scale_factor: f32) -> Option<DisplaySize> {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let width = f32::from(bounds.size.width) * scale;
    let height = f32::from(bounds.size.height) * scale;
    if !(width.is_finite() && height.is_finite()) || width < 1.0 || height < 1.0 {
        return None;
    }
    Some(
        DisplaySize {
            width: width.round() as u32,
            height: height.round() as u32,
            scale_percent: (scale * 100.0).round() as u32,
        }
        .normalized(),
    )
}

fn fit(bounds: Bounds<Pixels>, (fw, fh): (u32, u32)) -> Bounds<Pixels> {
    if fw == 0 || fh == 0 {
        return bounds;
    }
    let scale = (bounds.size.width / px(fw as f32))
        .min(bounds.size.height / px(fh as f32))
        .min(1.0);
    let w = px(fw as f32 * scale);
    let h = px(fh as f32 * scale);
    Bounds::new(
        point(
            bounds.left() + (bounds.size.width - w) / 2.0,
            bounds.top() + (bounds.size.height - h) / 2.0,
        ),
        size(w, h),
    )
}

impl Render for RdpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_image(window);
        self.sync_frame_state(window, cx);
        self.watch_window(window, cx);
        let focused = self.focus_handle.is_focused(window);
        if self.was_focused && !focused {
            // Avoid stuck keys on the server when focus leaves the view.
            self.release_all();
        }
        self.was_focused = focused;
        self.sync_clipboard(focused && window.is_window_active(), cx);
        self.sync_files(cx);
        let banner = self.render_banner(cx);

        let image = self.image.clone();
        let frame_size = self.frame_size;
        let target = Rc::clone(&self.target);
        let requested_size = Rc::clone(&self.requested_size);
        let services = self.services.clone();
        let session = self.session;
        let cursor = self.cursor_frame(cx);
        let area = canvas(
            move |bounds, window, _| {
                // Report size changes only; the engine debounces them. A
                // failed send (session not active) is retried next frame.
                if let Some(size) = display_size_for(bounds, window.scale_factor())
                    && requested_size.get() != Some(size)
                    && services
                        .sessions()
                        .send(session, EngineCommand::RdpResize(size))
                        .is_ok()
                {
                    requested_size.set(Some(size));
                }
                let rect = fit(bounds, frame_size);
                target.set(Some(rect));
                (rect, window.insert_hitbox(rect, HitboxBehavior::Normal))
            },
            move |bounds, (rect, hitbox), window, cx| {
                window.paint_quad(fill(bounds, gpui::black()));
                if let Some(image) = image {
                    let _ = window.paint_image(rect, Corners::default(), image, 0, false);
                }
                cursor.paint(bounds, rect, frame_size, hitbox, window, cx);
            },
        )
        .size_full();

        div()
            .id(SharedString::from(format!("rdp-{}", self.session)))
            .relative()
            .size_full()
            .bg(theme::background())
            // Files dragged from the file manager.
            .drag_over::<ExternalPaths>(|style, _, _, _| style.border_2().border_color(theme::accent()))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.drop_files(paths.paths(), cx);
            }))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up_out))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_mouse_up_out))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up_out))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .child(area)
            .children(banner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(10.0), px(20.0)), size(px(width), px(height)))
    }

    fn cursor_image(width: u32, height: u32, hotspot: (u32, u32)) -> Arc<CursorImage> {
        let pixels = vec![200; width as usize * height as usize * 4];
        Arc::new(CursorImage::new(width, height, hotspot, pixels).expect("valid"))
    }

    #[test]
    fn painted_cursors_follow_the_scale_of_the_image() {
        let image = cursor_image(32, 16, (8, 4));
        let target = bounds(800.0, 600.0);
        let at = |frame| painted_cursor_bounds(point(px(100.0), px(50.0)), &image, target, frame);
        assert_eq!(
            at((800, 600)),
            Bounds::new(point(px(92.0), px(46.0)), size(px(32.0), px(16.0)))
        );
        // The desktop is shown at half its size.
        assert_eq!(
            at((1600, 1200)),
            Bounds::new(point(px(96.0), px(48.0)), size(px(16.0), px(8.0)))
        );
    }

    #[test]
    fn the_cursor_area_is_in_device_pixels() {
        let rect = device_rect(bounds(100.0, 50.0), 1.5);
        assert_eq!((rect.left, rect.top, rect.right, rect.bottom), (15, 30, 165, 105));
    }

    /// A view over a mock session, alone in a test window.
    fn mock_session_view(
        cx: &mut gpui::TestAppContext,
    ) -> (
        tokio::runtime::Runtime,
        Services,
        SessionId,
        SharedFrame,
        gpui::Entity<RdpView>,
        &mut gpui::VisualTestContext,
    ) {
        use session_manager::testing::{MockBehavior, MockFactory};

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let dir = std::env::temp_dir().join("pearl-rdp-view-tests");
        let (frame, signal) = (SharedFrame::default(), Arc::new(RenderSignal::default()));
        let guard = runtime.enter();
        let (services, streams) = Services::new(
            &application::AppConfig::default(),
            storage::Store::open_in_memory().expect("store"),
            Arc::new(credentials::MemoryStore::default()),
            application::AppPaths {
                freerdp_dir: dir.join("freerdp"),
                downloads_dir: dir.join("downloads"),
            },
            runtime.handle().clone(),
        );
        // Nothing reads the events; the session manager must not wait.
        runtime.spawn(async move {
            let mut streams = streams;
            while streams.sessions.recv().await.is_some() {}
        });
        let session = services
            .sessions()
            .open(session_manager::OpenSession {
                profile_id: domain::ProfileId::new(),
                title: "desktop".into(),
                protocol: domain::Protocol::Rdp,
                kind: domain::SessionKind::Desktop,
                surface: protocol_api::SessionSurface::Frame {
                    frame: Arc::clone(&frame),
                    signal: Arc::clone(&signal),
                },
                factory: MockFactory::new(MockBehavior::Echo),
            })
            .expect("open");
        drop(guard);
        let (view, vcx) = cx.add_window_view({
            let (services, frame) = (services.clone(), Arc::clone(&frame));
            move |_, cx| RdpView::new(session, frame, signal, services, cx)
        });
        (runtime, services, session, frame, view, vcx)
    }

    /// Redraws the view until `done` (the mock engine runs on real threads).
    fn redraw_until(
        view: &gpui::Entity<RdpView>,
        cx: &mut gpui::VisualTestContext,
        done: impl Fn(&RdpView) -> bool,
    ) {
        for _ in 0..500 {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            if view.read_with(cx, |v, _| done(v)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the view did not reach the expected state");
    }

    #[gpui::test]
    fn a_new_connection_gets_the_view_size_again(cx: &mut gpui::TestAppContext) {
        let (_runtime, services, session, frame, view, cx) = mock_session_view(cx);
        redraw_until(&view, cx, |v| v.requested_size.get().is_some());

        // The connection ends and the user reconnects while the view is
        // hidden; the engine marks the new connection on the frame.
        services.sessions().disconnect(session).expect("disconnect");
        for _ in 0..500 {
            if services
                .sessions()
                .snapshot(session)
                .is_some_and(|s| !s.status.is_active())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        frame.lock().expect("lock").begin_connection();
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| v.requested_size.get()), None);

        services.sessions().reconnect(session).expect("reconnect");
        redraw_until(&view, cx, |v| v.requested_size.get().is_some());
        services.sessions().close(session).expect("close");
    }

    #[gpui::test]
    fn the_cursor_changes_without_uploading_the_desktop(cx: &mut gpui::TestAppContext) {
        let (_runtime, services, session, frame, view, cx) = mock_session_view(cx);
        let image = |v: &RdpView| v.image.as_ref().map(|i| i.id);
        frame.lock().expect("lock").resize(64, 48).expect("valid");
        redraw_until(&view, cx, |v| v.image.is_some());
        let desktop = view.read_with(cx, |v, _| image(v));
        assert!(view.read_with(cx, |v, _| v.cursor_output.is_none()));

        let cursor = RemoteCursor::Image(cursor_image(8, 8, (1, 1)));
        frame.lock().expect("lock").set_cursor(cursor.clone());
        redraw_until(&view, cx, |v| v.cursor == cursor);
        // Test windows have no native cursor: it is painted.
        let first = view.read_with(cx, |v, _| v.cursor_image.as_ref().map(|i| i.id));
        assert!(first.is_some());
        cx.simulate_mouse_move(point(px(20.0), px(20.0)), None, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |v, _| v.cursor_image.as_ref().map(|i| i.id)),
            first,
            "the texture is kept while the cursor does not change"
        );

        frame.lock().expect("lock").set_cursor(RemoteCursor::Hidden);
        redraw_until(&view, cx, |v| v.cursor == RemoteCursor::Hidden);
        assert!(view.read_with(cx, |v, _| v.cursor_image.is_none()));

        // A reconnect starts with the arrow.
        frame.lock().expect("lock").begin_connection();
        redraw_until(&view, cx, |v| v.cursor == RemoteCursor::Default);
        assert_eq!(view.read_with(cx, |v, _| image(v)), desktop);
        services.sessions().close(session).expect("close");
    }

    #[test]
    fn display_size_uses_device_pixels() {
        let size = display_size_for(bounds(1000.0, 600.0), 1.5).expect("size");
        assert_eq!((size.width, size.height, size.scale_percent), (1500, 900, 150));
    }

    #[test]
    fn display_size_is_normalized() {
        let size = display_size_for(bounds(1001.0, 50.0), 1.0).expect("size");
        assert_eq!((size.width, size.height, size.scale_percent), (1000, 200, 100));
    }

    #[test]
    fn empty_or_invalid_views_request_nothing() {
        assert_eq!(display_size_for(bounds(0.0, 600.0), 1.0), None);
        assert_eq!(display_size_for(bounds(800.0, f32::NAN), 1.0), None);
        let fallback = display_size_for(bounds(800.0, 600.0), f32::NAN).expect("size");
        assert_eq!(fallback.scale_percent, 100);
    }

    #[test]
    fn remote_line_endings_follow_the_local_platform() {
        assert_eq!(local_clipboard_text("a\r\nb".into(), true), "a\r\nb");
        assert_eq!(local_clipboard_text("a\r\nb\r\n".into(), false), "a\nb\n");
        assert_eq!(local_clipboard_text("a\nb".into(), false), "a\nb");
    }

    #[test]
    fn local_files_are_offered_once_and_never_echoed() {
        let a = vec![PathBuf::from("/x/a.exe")];
        let b = vec![PathBuf::from("/x/b.exe")];
        assert!(files_offer(&a, None));
        assert!(!files_offer(&a, Some(&a)));
        assert!(files_offer(&b, Some(&a)));
        assert!(!files_offer(&[], None));
    }

    #[test]
    fn file_banners_describe_each_outcome() {
        let folder = Path::new("/home/user/Downloads");
        let offered = notice_banner(
            &FileNotice::Offered {
                files: 2,
                bytes: 2048,
            },
            folder,
            false,
        );
        assert!(offered.text.contains("2 files") && offered.text.contains("2.0 KiB"));
        assert!(offered.auto_hide && !offered.error);
        let saved = FileNotice::Saved {
            saved: vec![folder.join("a.pdf"), folder.join("Tools")],
            files: 3,
            bytes: 10,
        };
        let on_clipboard = notice_banner(&saved, folder, true);
        assert!(
            on_clipboard
                .text
                .starts_with("Saved in Downloads: “a.pdf” and “Tools”")
        );
        assert!(on_clipboard.text.contains("paste them anywhere"));
        assert!(!on_clipboard.auto_hide);
        assert!(
            !notice_banner(&saved, folder, false)
                .text
                .contains("paste them anywhere")
        );
        let failed = FileNotice::SaveFailed {
            reason: "the copy was interrupted".into(),
            saved: vec![folder.join("a.pdf")],
            cancelled: false,
        };
        let failed = notice_banner(&failed, folder, false);
        assert!(failed.error && failed.text.contains("Kept in Downloads: “a.pdf”"));
        let cancelled = FileNotice::SaveFailed {
            reason: String::new(),
            saved: vec![],
            cancelled: true,
        };
        assert_eq!(notice_banner(&cancelled, folder, false).text, "Copy cancelled.");
        let rejected = notice_banner(&FileNotice::OfferRejected("too many".into()), folder, false);
        assert!(rejected.error && !rejected.auto_hide);
    }

    #[test]
    fn remote_files_and_progress_are_summarized() {
        let names = |n: usize| (0..n).map(|i| format!("f{i}")).collect::<Vec<_>>();
        assert_eq!(name_list(&names(1)), "“f0”");
        assert_eq!(name_list(&names(2)), "“f0” and “f1”");
        assert_eq!(name_list(&names(5)), "“f0”, “f1” and 3 more");
        let summary = RemoteFilesSummary {
            names: names(1),
            files: 1,
            total_bytes: Some(1536),
        };
        assert_eq!(
            remote_files_text(&summary),
            "Copied on the remote computer: “f0” (1.5 KiB)"
        );
        let progress = FileProgress {
            files_done: 1,
            files_total: 4,
            bytes_done: 50,
            bytes_total: 200,
        };
        assert_eq!(
            progress_text(&progress),
            "Saving files from the remote computer… 1/4 files · 25%"
        );
        let unknown = FileProgress {
            bytes_total: 0,
            ..progress
        };
        assert!(!progress_text(&unknown).contains('%'));
    }

    #[test]
    fn local_text_is_offered_once_and_never_echoed() {
        assert_eq!(clipboard_offer(None, None), None);
        let (local, text) = clipboard_offer(Some("copied".into()), None).expect("offer");
        assert_eq!((local.as_str(), text.as_str()), ("copied", "copied"));
        // Same text as last exchanged (sent before or received from the
        // server): not offered again.
        assert_eq!(clipboard_offer(Some("copied".into()), Some("copied")), None);
        assert!(clipboard_offer(Some("new".into()), Some("copied")).is_some());
        // Empty or oversized text is never offered.
        assert_eq!(clipboard_offer(Some(String::new()), None), None);
        let huge = "x".repeat(protocol_api::MAX_CLIPBOARD_TEXT_BYTES + 1);
        assert_eq!(clipboard_offer(Some(huge), None), None);
    }

    #[test]
    fn modifiers_are_synced_to_the_local_state() {
        let none = Modifiers::default();
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };
        let ctrl_shift = Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        };
        assert!(modifier_transitions(none, none).is_empty());
        assert!(modifier_transitions(alt, alt).is_empty());
        // A missed Alt release (Alt+Tab) is corrected by the next event.
        assert_eq!(modifier_transitions(alt, none), vec![("alt", false)]);
        assert_eq!(
            modifier_transitions(alt, ctrl_shift),
            vec![("shift", true), ("control", true), ("alt", false)]
        );
        // Every transition maps to a scancode.
        for (name, _) in modifier_transitions(
            none,
            Modifiers {
                platform: true,
                ..ctrl_shift
            },
        ) {
            assert!(scancode_for_key(name).is_some(), "{name}");
        }
    }
}
