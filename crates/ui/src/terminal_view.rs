//! Terminal view: renders a [`TerminalSnapshot`] and forwards input.
//!
//! The view never owns the connection: it reads the shared terminal state
//! and sends typed commands to the session manager. Rendering happens only
//! when the view is visible; hidden sessions keep processing output.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, PoisonError};

use application::Services;
use application::ui_prefs::{DEFAULT_TERMINAL_FONT_SIZE, clamp_terminal_font_size};
use domain::{Protocol, SessionId};
use gpui::{
    App, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable, FontStyle, FontWeight, Global,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollDelta,
    ScrollWheelEvent, SharedString, StrikethroughStyle, TextRun, UnderlineStyle, Window, canvas, div, fill,
    font, point, prelude::*, px, size,
};
use protocol_api::{EngineCommand, RenderSignal, SharedTerminal};
use terminal_engine::input::{
    Key, MAX_PASTE_BYTES, MAX_SSH_INPUT_BYTES, Modifiers, encode_key, encode_paste,
};
use terminal_engine::{InputMode, TerminalSnapshot, clamp_size};

use crate::sftp_panel::SftpPanel;
use crate::theme;

const LINE_HEIGHT_FACTOR: f32 = 1.25;

/// Font of every terminal view, shared by all windows. Changed by the zoom
/// shortcuts; the application state saves the size in the layout
/// preferences.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalFont {
    /// Size in pixels.
    pub size: f32,
    /// Font family.
    pub family: SharedString,
}

impl Default for TerminalFont {
    fn default() -> Self {
        Self {
            size: DEFAULT_TERMINAL_FONT_SIZE,
            family: theme::mono_font_family().into(),
        }
    }
}

impl Global for TerminalFont {}

impl TerminalFont {
    fn current(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }
}

/// Font zoom asked by a keystroke: platform key (Cmd) on macOS, Ctrl
/// elsewhere, with `=`/`+`, `-` or `0`. The new size, or `None` when the
/// keystroke is not a zoom shortcut (it then goes to the remote side).
fn zoomed_size(key: &str, m: &gpui::Modifiers, size: f32) -> Option<f32> {
    let zoom_key = if cfg!(target_os = "macos") {
        m.platform && !m.control
    } else {
        m.control && !m.platform
    };
    if !zoom_key || m.alt {
        return None;
    }
    // `+` needs Shift on many layouts; `-` and `0` do not, so Ctrl+Shift+-
    // (Ctrl+_) still reaches the remote side.
    let size = match (key, m.shift) {
        ("=" | "+", _) => size + 1.0,
        ("-", false) => size - 1.0,
        ("0", false) => DEFAULT_TERMINAL_FONT_SIZE,
        _ => return None,
    };
    Some(clamp_terminal_font_size(size))
}

#[derive(Clone, Copy)]
struct Geometry {
    origin: gpui::Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    font_size: Pixels,
}

/// A paste was refused before queuing any of its contents.
#[derive(Debug)]
pub(crate) struct PasteRefused(pub &'static str);

impl gpui::EventEmitter<PasteRefused> for TerminalView {}

fn prepare_paste(text: &str, mode: InputMode, protocol: Protocol) -> Result<Vec<u8>, PasteRefused> {
    if text.len() > MAX_PASTE_BYTES {
        return Err(PasteRefused("Paste refused. The clipboard text exceeds 1 MiB."));
    }
    // Bracketed paste adds markers, while newline normalization can shorten
    // the text. Check the actual command before handing it to the engine.
    let bytes = encode_paste(text, mode);
    if protocol == Protocol::Ssh && bytes.len() > MAX_SSH_INPUT_BYTES {
        return Err(PasteRefused(
            "Paste refused. SSH accepts up to 64 KiB after encoding.",
        ));
    }
    if bytes.len() > MAX_PASTE_BYTES {
        return Err(PasteRefused("Paste refused. The encoded text exceeds 1 MiB."));
    }
    Ok(bytes)
}

/// Terminal view of one SSH or local session.
pub struct TerminalView {
    session: SessionId,
    terminal: SharedTerminal,
    signal: Arc<RenderSignal>,
    services: Services,
    focus_handle: FocusHandle,
    geometry: Rc<Cell<Option<Geometry>>>,
    last_size: Rc<Cell<(u16, u16)>>,
    selecting: bool,
    sftp_available: bool,
    sftp: Option<Entity<SftpPanel>>,
}

impl TerminalView {
    /// Creates the view.
    pub fn new(
        session: SessionId,
        terminal: SharedTerminal,
        signal: Arc<RenderSignal>,
        sftp_available: bool,
        services: Services,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            session,
            terminal,
            signal,
            services,
            focus_handle: cx.focus_handle(),
            geometry: Rc::new(Cell::new(None)),
            last_size: Rc::new(Cell::new((0, 0))),
            selecting: false,
            sftp_available,
            sftp: None,
        }
    }

    /// Toggles the SFTP panel.
    pub fn toggle_sftp(&mut self, cx: &mut Context<Self>) {
        if self.sftp.take().is_none() && self.sftp_available {
            let services = self.services.clone();
            let session = self.session;
            self.sftp = Some(cx.new(|cx| SftpPanel::new(session, services, cx)));
        }
        cx.notify();
    }

    /// Terminal size computed by the last layout, `(0, 0)` before.
    #[cfg(test)]
    pub fn laid_out_size(&self) -> (u16, u16) {
        self.last_size.get()
    }

    /// Whether the SFTP panel is open.
    pub fn sftp_open(&self) -> bool {
        self.sftp.is_some()
    }

    /// Whether SFTP can be used.
    pub fn sftp_available(&self) -> bool {
        self.sftp_available
    }

    fn send(&self, bytes: Vec<u8>) -> bool {
        bytes.is_empty()
            || self
                .services
                .sessions()
                .send(self.session, EngineCommand::TerminalInput(bytes))
                .is_ok()
    }

    /// Copies the selection to the clipboard.
    pub fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let text = self
            .terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .selection_text();
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Pastes the clipboard.
    pub fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let Some(snapshot) = self.services.sessions().snapshot(self.session) else {
            return;
        };
        let mode = self
            .terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .input_mode();
        match prepare_paste(&text, mode, snapshot.protocol) {
            Err(error) => cx.emit(error),
            Ok(bytes) => {
                if !self.send(bytes) {
                    cx.emit(PasteRefused(
                        "Paste refused. The terminal is busy or disconnected.",
                    ));
                }
            }
        }
    }

    fn cell_at(&self, position: gpui::Point<Pixels>) -> Option<(u16, u16)> {
        let geometry = self.geometry.get()?;
        let x = ((position.x - geometry.origin.x) / geometry.cell_width)
            .floor()
            .max(0.0);
        let y = ((position.y - geometry.origin.y) / geometry.line_height)
            .floor()
            .max(0.0);
        Some((
            x.min(f32::from(u16::MAX)) as u16,
            y.min(f32::from(u16::MAX)) as u16,
        ))
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle);
        if let Some((col, row)) = self.cell_at(event.position) {
            let mut term = self.terminal.lock().unwrap_or_else(PoisonError::into_inner);
            term.clear_selection();
            term.start_selection(col, row);
            self.selecting = true;
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.selecting
            && event.pressed_button == Some(MouseButton::Left)
            && let Some((col, row)) = self.cell_at(event.position)
        {
            self.terminal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .update_selection(col, row);
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.selecting = false;
        let mut term = self.terminal.lock().unwrap_or_else(PoisonError::into_inner);
        if term.selection_text().is_none() {
            term.clear_selection();
        }
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let line_height = self
            .geometry
            .get()
            .map(|g| g.line_height)
            .unwrap_or(px(DEFAULT_TERMINAL_FONT_SIZE * LINE_HEIGHT_FACTOR));
        let lines = match event.delta {
            ScrollDelta::Lines(delta) => delta.y.round() as i32,
            ScrollDelta::Pixels(delta) => (delta.y / line_height).round() as i32,
        };
        if lines != 0 {
            self.terminal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .scroll(lines.clamp(-1000, 1000));
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        let mods = Modifiers {
            ctrl: m.control,
            alt: m.alt,
            shift: m.shift,
        };
        // Local shortcuts (Ctrl+Shift+C/V like most terminals).
        if m.control && m.shift && keystroke.key.eq_ignore_ascii_case("c") {
            self.copy_selection(cx);
            cx.stop_propagation();
            return;
        }
        if m.control && m.shift && keystroke.key.eq_ignore_ascii_case("v") {
            self.paste(cx);
            cx.stop_propagation();
            return;
        }
        let font = TerminalFont::current(cx);
        if let Some(size) = zoomed_size(&keystroke.key, m, font.size) {
            if size != font.size {
                cx.set_global(TerminalFont { size, ..font });
                cx.refresh_windows();
            }
            cx.stop_propagation();
            return;
        }
        if m.shift && (keystroke.key == "pageup" || keystroke.key == "pagedown") {
            let (_, rows) = self.last_size.get();
            let page = i32::from(rows.max(2) - 1);
            let delta = if keystroke.key == "pageup" { page } else { -page };
            self.terminal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .scroll(delta);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if m.platform {
            return;
        }
        let key = match keystroke.key.as_str() {
            "enter" => Key::Enter,
            "tab" => Key::Tab,
            "backspace" => Key::Backspace,
            "escape" => Key::Escape,
            "up" => Key::Up,
            "down" => Key::Down,
            "left" => Key::Left,
            "right" => Key::Right,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" => Key::PageUp,
            "pagedown" => Key::PageDown,
            "insert" => Key::Insert,
            "delete" => Key::Delete,
            "space" => Key::Text(" ".to_owned()),
            other => {
                if let Some(n) = other.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                    Key::F(n)
                } else if m.control || m.alt {
                    Key::Text(other.to_owned())
                } else if let Some(text) = &keystroke.key_char {
                    Key::Text(text.clone())
                } else {
                    return;
                }
            }
        };
        let mode = {
            let mut term = self.terminal.lock().unwrap_or_else(PoisonError::into_inner);
            term.clear_selection();
            term.input_mode()
        };
        // Alt+text from key_char already contains the composed character on
        // some layouts; only Ctrl/Alt with ASCII keys get escape encoding.
        let mods = if matches!(key, Key::Text(_)) && !m.control && !m.alt {
            Modifiers::default()
        } else {
            mods
        };
        if let Some(bytes) = encode_key(&key, mods, mode) {
            self.send(bytes);
        }
        cx.stop_propagation();
    }

    fn snapshot(&self) -> TerminalSnapshot {
        // Clear before reading so no update is missed.
        self.signal.clear();
        self.terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot()
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn paint_snapshot(
    snapshot: &TerminalSnapshot,
    bounds: Bounds<Pixels>,
    geometry: Geometry,
    family: SharedString,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let background = theme::hsla_from_u32(snapshot.background.to_u32());
    window.paint_quad(fill(bounds, background));
    let base = font(family);
    let font_size = geometry.font_size;
    let cw = geometry.cell_width;
    let lh = geometry.line_height;

    for (row, line) in snapshot.lines.iter().enumerate() {
        let y = bounds.top() + lh * row as f32;
        if y > bounds.bottom() {
            break;
        }
        let mut col = 0usize;
        for run in &line.runs {
            let x = bounds.left() + cw * col as f32;
            let width = cw * run.columns as f32;
            if run.style.bg != snapshot.background {
                window.paint_quad(fill(
                    Bounds::new(point(x, y), size(width, lh)),
                    theme::hsla_from_u32(run.style.bg.to_u32()),
                ));
            }
            let blank = run.text.chars().all(|c| c == ' ');
            if !blank || run.style.underline || run.style.strikeout {
                let mut run_font = base.clone();
                if run.style.bold {
                    run_font.weight = FontWeight::BOLD;
                }
                if run.style.italic {
                    run_font.style = FontStyle::Italic;
                }
                let color = theme::hsla_from_u32(run.style.fg.to_u32());
                let text_run = TextRun {
                    len: run.text.len(),
                    font: run_font,
                    color,
                    background_color: None,
                    underline: run.style.underline.then_some(UnderlineStyle {
                        color: Some(color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    strikethrough: run.style.strikeout.then_some(StrikethroughStyle {
                        color: Some(color),
                        thickness: px(1.0),
                    }),
                };
                let one_cell_per_char = run.columns == run.text.chars().count();
                let shaped = window.text_system().shape_line(
                    SharedString::from(run.text.clone()),
                    font_size,
                    &[text_run],
                    one_cell_per_char.then_some(cw),
                );
                let _ = shaped.paint(point(x, y), lh, window, cx);
            }
            col += run.columns;
        }
    }

    if let Some((col, row)) = snapshot.cursor {
        let origin = point(
            bounds.left() + cw * f32::from(col),
            bounds.top() + lh * f32::from(row),
        );
        let cell = Bounds::new(origin, size(cw, lh));
        let color = theme::hsla_from_u32(snapshot.cursor_color.to_u32());
        if focused {
            window.paint_quad(fill(cell, color.opacity(0.55)));
        } else {
            window.paint_quad(gpui::outline(cell, color, gpui::BorderStyle::Solid));
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.snapshot();
        let focused = self.focus_handle.is_focused(window);

        let TerminalFont { size, family } = TerminalFont::current(cx);
        let font_size = px(size);
        let font_id = window.text_system().resolve_font(&font(family.clone()));
        let cell_width = window
            .text_system()
            .advance(font_id, font_size, 'm')
            .map(|s| s.width)
            .unwrap_or(px(size * 0.6));
        let line_height = px((size * LINE_HEIGHT_FACTOR).round());

        let geometry_slot = Rc::clone(&self.geometry);
        let last_size = Rc::clone(&self.last_size);
        let services = self.services.clone();
        let session = self.session;
        let terminal_area = canvas(
            move |bounds, _window, _cx| {
                let geometry = Geometry {
                    origin: bounds.origin,
                    cell_width,
                    line_height,
                    font_size,
                };
                geometry_slot.set(Some(geometry));
                let cols = (bounds.size.width / cell_width).floor().max(1.0) as u16;
                let rows = (bounds.size.height / line_height).floor().max(1.0) as u16;
                let (cols, rows) = clamp_size(cols, rows);
                if last_size.get() != (cols, rows) {
                    last_size.set((cols, rows));
                    // The engine resizes the grid and notifies the server.
                    let _ = services
                        .sessions()
                        .send(session, EngineCommand::TerminalResize { cols, rows });
                }
                geometry
            },
            move |bounds, geometry, window, cx| {
                paint_snapshot(&snapshot, bounds, geometry, family, focused, window, cx);
            },
        )
        .size_full();

        let mut root = div().flex().flex_row().size_full().child(
            div()
                .id(SharedString::from(format!("terminal-{}", self.session)))
                .flex_1()
                .h_full()
                .p_1()
                .bg(theme::hsla_from_u32(
                    terminal_engine::Rgb {
                        r: 0x18,
                        g: 0x18,
                        b: 0x1b,
                    }
                    .to_u32(),
                ))
                .track_focus(&self.focus_handle)
                .on_key_down(cx.listener(Self::on_key_down))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                .on_mouse_move(cx.listener(Self::on_mouse_move))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                .on_scroll_wheel(cx.listener(Self::on_scroll))
                .child(terminal_area),
        );
        if let Some(panel) = &self.sftp {
            root = root.child(panel.clone());
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_paste_limit_applies_to_encoded_bytes() {
        let plain = InputMode::default();
        let bracketed = InputMode {
            bracketed_paste: true,
            ..plain
        };
        let limit = MAX_SSH_INPUT_BYTES;
        let paste = |text: &str, mode| prepare_paste(text, mode, Protocol::Ssh);
        for n in [limit - 1, limit] {
            assert_eq!(paste(&"a".repeat(n), plain).unwrap().len(), n);
        }
        assert!(paste(&"a".repeat(limit + 1), plain).is_err());
        assert_eq!(
            paste(&"é".repeat((limit - 12) / 2), bracketed).unwrap().len(),
            limit
        );
        assert!(paste(&"a".repeat(limit - 11), bracketed).is_err());
        assert_eq!(paste(&"\r\n".repeat(limit), plain).unwrap().len(), limit);
        assert!(paste(&"a".repeat(100 * 1024), plain).is_err());
        assert!(prepare_paste(&"a".repeat(MAX_PASTE_BYTES), plain, Protocol::Local).is_ok());
        assert!(prepare_paste(&"a".repeat(MAX_PASTE_BYTES + 1), plain, Protocol::Local).is_err());
        assert!(prepare_paste(&"a".repeat(MAX_PASTE_BYTES), bracketed, Protocol::Local).is_err());
    }

    fn mods(primary: bool, shift: bool, alt: bool) -> gpui::Modifiers {
        gpui::Modifiers {
            control: primary && !cfg!(target_os = "macos"),
            platform: primary && cfg!(target_os = "macos"),
            shift,
            alt,
            ..Default::default()
        }
    }

    #[test]
    fn zoom_shortcuts_change_the_size_within_bounds() {
        assert_eq!(zoomed_size("=", &mods(true, false, false), 14.0), Some(15.0));
        assert_eq!(zoomed_size("+", &mods(true, true, false), 14.0), Some(15.0));
        assert_eq!(zoomed_size("-", &mods(true, false, false), 14.0), Some(13.0));
        assert_eq!(
            zoomed_size("0", &mods(true, false, false), 20.0),
            Some(DEFAULT_TERMINAL_FONT_SIZE)
        );
        assert_eq!(zoomed_size("=", &mods(true, false, false), 32.0), Some(32.0));
        assert_eq!(zoomed_size("-", &mods(true, false, false), 8.0), Some(8.0));
    }

    #[test]
    fn other_keystrokes_go_to_the_remote_side() {
        assert_eq!(zoomed_size("=", &mods(false, false, false), 14.0), None);
        assert_eq!(zoomed_size("-", &mods(true, true, false), 14.0), None);
        assert_eq!(zoomed_size("=", &mods(true, false, true), 14.0), None);
        assert_eq!(zoomed_size("c", &mods(true, false, false), 14.0), None);
    }
}
