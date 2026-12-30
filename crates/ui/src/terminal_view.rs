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
    AnyElement, App, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable, FontStyle, FontWeight,
    Global, KeyDownEvent, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, ScrollDelta, ScrollWheelEvent, SharedString, StrikethroughStyle, Subscription, TextRun,
    UnderlineStyle, Window, anchored, canvas, deferred, div, fill, font, point, prelude::*, px, size,
};
use protocol_api::{EngineCommand, RenderSignal, SharedTerminal};
use session_manager::ManagerError;
use terminal_engine::input::{
    Key, MAX_PASTE_BYTES, MAX_SSH_INPUT_BYTES, Modifiers, encode_key, encode_paste,
};
use terminal_engine::{InputMode, Link, MAX_SEARCH_CHARS, SelectionKind, TerminalSnapshot, clamp_size};

use crate::i18n::{t, t_key, tn};
use crate::root::{actions_row, menu_item, menu_item_disabled, plain_modal};
use crate::sftp_panel::SftpPanel;
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, small_button, tooltip};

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

const MACOS: bool = cfg!(target_os = "macos");

/// Terminal command bound to a keystroke, handled locally (never sent to
/// the remote side).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shortcut {
    Copy,
    Paste,
    SelectAll,
    Find,
}

/// The local shortcut of a keystroke. On macOS: Cmd+C, Cmd+V, Cmd+A and
/// Cmd+F (Cmd keystrokes never reach the remote side). Everywhere:
/// Ctrl+Shift+C and Ctrl+Shift+V; outside macOS also Ctrl+Shift+F. These
/// Ctrl+Shift letters encode like Ctrl+letter, which still gets through.
fn shortcut_for(key: &str, m: &gpui::Modifiers, macos: bool) -> Option<Shortcut> {
    let cmd = macos && m.platform && !m.control && !m.alt && !m.shift;
    // Not with Alt: AltGr is Ctrl+Alt on Windows layouts.
    let ctrl_shift = m.control && m.shift && !m.alt && !m.platform;
    match key.to_ascii_lowercase().as_str() {
        "c" if cmd || ctrl_shift => Some(Shortcut::Copy),
        "v" if cmd || ctrl_shift => Some(Shortcut::Paste),
        "a" if cmd => Some(Shortcut::SelectAll),
        "f" if cmd || (ctrl_shift && !macos) => Some(Shortcut::Find),
        _ => None,
    }
}

fn shortcut_label_for(shortcut: Shortcut, macos: bool) -> Option<&'static str> {
    Some(match (shortcut, macos) {
        (Shortcut::Copy, true) => "Cmd+C",
        (Shortcut::Copy, false) => "Ctrl+Shift+C",
        (Shortcut::Paste, true) => "Cmd+V",
        (Shortcut::Paste, false) => "Ctrl+Shift+V",
        (Shortcut::SelectAll, true) => "Cmd+A",
        (Shortcut::SelectAll, false) => return None,
        (Shortcut::Find, true) => "Cmd+F",
        (Shortcut::Find, false) => "Ctrl+Shift+F",
    })
}

/// Menu label followed by the shortcut of this platform, if any.
pub(crate) fn menu_label(label: &str, shortcut: Shortcut) -> String {
    match shortcut_label_for(shortcut, MACOS) {
        Some(keys) => format!("{label}  ({keys})"),
        None => label.to_owned(),
    }
}

/// Modifier that makes a click open a link: Cmd on macOS, Ctrl elsewhere.
fn link_modifier(m: &gpui::Modifiers, macos: bool) -> bool {
    if macos {
        m.platform && !m.control
    } else {
        m.control && !m.platform
    }
}

fn selection_kind(click_count: usize) -> SelectionKind {
    match click_count {
        0 | 1 => SelectionKind::Cells,
        2 => SelectionKind::Word,
        _ => SelectionKind::Line,
    }
}

/// Lines shown in the multi-line paste preview, and their length.
const PREVIEW_LINES: usize = 5;
const PREVIEW_LINE_CHARS: usize = 120;

fn paste_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split("\r\n").flat_map(|part| part.split(['\r', '\n']))
}

/// Number of lines of a paste that contains a line break (it would run a
/// command), `None` for a single-line paste, sent without asking.
fn multiline_paste(text: &str) -> Option<usize> {
    if !text.contains(['\r', '\n']) {
        return None;
    }
    let trailing = usize::from(text.ends_with(['\r', '\n']));
    Some(paste_lines(text).count() - trailing)
}

/// First lines of a paste, shortened, control characters made visible.
fn paste_preview(text: &str) -> Vec<String> {
    paste_lines(text)
        .take(PREVIEW_LINES)
        .map(|line| {
            let mut shown: String = line
                .chars()
                .take(PREVIEW_LINE_CHARS)
                .map(|c| match c {
                    '\t' => ' ',
                    // Control, zero-width and bidi override characters
                    // could hide what the preview shows.
                    c if c.is_control()
                        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}') =>
                    {
                        '\u{fffd}'
                    }
                    c => c,
                })
                .collect();
            if line.chars().count() > PREVIEW_LINE_CHARS {
                shown.push('…');
            }
            shown
        })
        .collect()
}

/// The open search bar.
struct SearchBar {
    input: Entity<TextInput>,
    query: String,
    no_match: bool,
    _subscriptions: [Subscription; 2],
}

#[derive(Clone, Copy)]
struct Geometry {
    origin: gpui::Point<Pixels>,
    size: gpui::Size<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    font_size: Pixels,
}

impl Geometry {
    /// Columns and rows that fit.
    fn cells(&self) -> (u16, u16) {
        let cols = (self.size.width / self.cell_width).floor().max(1.0) as u16;
        let rows = (self.size.height / self.line_height).floor().max(1.0) as u16;
        clamp_size(cols, rows)
    }
}

/// A paste was refused before queuing any of its contents.
#[derive(Debug)]
pub(crate) struct PasteRefused(pub &'static str);

impl gpui::EventEmitter<PasteRefused> for TerminalView {}

fn prepare_paste(text: &str, mode: InputMode, protocol: Protocol) -> Result<Vec<u8>, PasteRefused> {
    if text.len() > MAX_PASTE_BYTES {
        return Err(PasteRefused(t(
            "Paste refused. The clipboard text exceeds 1 MiB.",
        )));
    }
    // Bracketed paste adds markers, while newline normalization can shorten
    // the text. Check the actual command before handing it to the engine.
    let bytes = encode_paste(text, mode);
    if protocol == Protocol::Ssh && bytes.len() > MAX_SSH_INPUT_BYTES {
        return Err(PasteRefused(t(
            "Paste refused. SSH accepts up to 64 KiB after encoding.",
        )));
    }
    if bytes.len() > MAX_PASTE_BYTES {
        return Err(PasteRefused(t("Paste refused. The encoded text exceeds 1 MiB.")));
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
    /// Last size the session accepted.
    last_size: Rc<Cell<(u16, u16)>>,
    selecting: bool,
    sftp_available: bool,
    sftp: Option<Entity<SftpPanel>>,
    context_menu: Option<gpui::Point<Pixels>>,
    search: Option<SearchBar>,
    /// Multi-line clipboard text waiting for confirmation.
    pending_paste: Option<String>,
    /// Link under the pointer while the link modifier is held.
    hover_link: Option<Link>,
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
            context_menu: None,
            search: None,
            pending_paste: None,
            hover_link: None,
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

    /// Sends the size again once the session runs: a connection that ended
    /// may have accepted it without applying it.
    pub fn forget_size(&self) {
        self.last_size.set((0, 0));
    }

    /// Terminal size computed by the last layout, `(0, 0)` before.
    pub fn laid_out_size(&self) -> (u16, u16) {
        self.geometry.get().map_or((0, 0), |g| g.cells())
    }

    /// Size of the terminal grid, changed by the engine.
    #[cfg(test)]
    pub fn grid_size(&self) -> (u16, u16) {
        self.terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .size()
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

    /// Pastes the clipboard. Text with a line break is only sent once the
    /// user confirms it.
    pub fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        if multiline_paste(&text).is_none() {
            self.send_paste(&text, cx);
            return;
        }
        // An oversized paste is refused without asking first.
        match self.prepared_paste(&text) {
            None => {}
            Some(Err(error)) => cx.emit(error),
            Some(Ok(_)) => {
                self.context_menu = None;
                self.pending_paste = Some(text);
                cx.notify();
            }
        }
    }

    fn prepared_paste(&self, text: &str) -> Option<Result<Vec<u8>, PasteRefused>> {
        let snapshot = self.services.sessions().snapshot(self.session)?;
        let mode = self
            .terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .input_mode();
        Some(prepare_paste(text, mode, snapshot.protocol))
    }

    fn send_paste(&mut self, text: &str, cx: &mut Context<Self>) {
        match self.prepared_paste(text) {
            None => {}
            Some(Err(error)) => cx.emit(error),
            Some(Ok(bytes)) => {
                if !self.send(bytes) {
                    cx.emit(PasteRefused(t(
                        "Paste refused. The terminal is busy or disconnected.",
                    )));
                }
            }
        }
    }

    fn confirm_paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.pending_paste.take() {
            self.send_paste(&text, cx);
        }
        cx.notify();
    }

    fn cancel_paste(&mut self, cx: &mut Context<Self>) {
        self.pending_paste = None;
        cx.notify();
    }

    /// Whether a multi-line paste waits for confirmation.
    #[cfg(test)]
    pub fn paste_pending(&self) -> bool {
        self.pending_paste.is_some()
    }

    /// Text of the selection.
    #[cfg(test)]
    pub fn selection_text(&self) -> Option<String> {
        self.terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .selection_text()
    }

    /// Text of the visible lines.
    #[cfg(test)]
    pub fn screen_text(&self) -> String {
        let snapshot = self
            .terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot();
        snapshot
            .lines
            .iter()
            .map(|line| line.text().trim_end().to_owned() + "\n")
            .collect()
    }

    /// Centre of a viewport cell, once laid out.
    #[cfg(test)]
    pub fn cell_center(&self, col: u16, row: u16) -> Option<gpui::Point<Pixels>> {
        let g = self.geometry.get()?;
        Some(point(
            g.origin.x + g.cell_width * (f32::from(col) + 0.5),
            g.origin.y + g.line_height * (f32::from(row) + 0.5),
        ))
    }

    /// Whether the search bar is open.
    #[cfg(test)]
    pub fn search_open(&self) -> bool {
        self.search.is_some()
    }

    /// Selects the whole scrollback and screen.
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .select_all();
        cx.notify();
    }

    /// Opens the search bar (or focuses it).
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        if self.search.is_none() {
            let input = cx.new(|cx| {
                TextInput::new(cx, t_key("Find in the terminal")).with_max_len(MAX_SEARCH_CHARS * 4)
            });
            let changed = cx.observe(&input, |this, input, cx| {
                let query = input.read(cx).text().to_owned();
                this.run_search(query, cx);
            });
            let submitted = cx.subscribe(&input, |this, _, _: &Submitted, cx| this.search_step(true, cx));
            self.search = Some(SearchBar {
                input,
                query: String::new(),
                no_match: false,
                _subscriptions: [changed, submitted],
            });
        }
        if let Some(bar) = &self.search {
            window.focus(&bar.input.focus_handle(cx));
        }
        cx.notify();
    }

    /// Searches for a new query from the bottom of the scrollback.
    fn run_search(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        if bar.query == query {
            return;
        }
        let mut term = self.terminal.lock().unwrap_or_else(PoisonError::into_inner);
        term.clear_selection();
        let found = term.set_search(&query) && term.search_step(true);
        bar.no_match = !query.is_empty() && !found;
        bar.query = query;
        cx.notify();
    }

    /// Goes to the next match up (towards older output) or down.
    fn search_step(&mut self, upwards: bool, cx: &mut Context<Self>) {
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        if bar.query.is_empty() {
            return;
        }
        bar.no_match = !self
            .terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .search_step(upwards);
        cx.notify();
    }

    /// Closes the search bar and gives the keyboard back to the terminal.
    /// The current match stays selected.
    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            self.terminal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear_search();
        }
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn on_search_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "escape" => self.close_search(window, cx),
            // Enter is the field's submit event.
            "enter" if keystroke.modifiers.shift => self.search_step(false, cx),
            _ => return,
        }
        cx.stop_propagation();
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

    /// Viewport cell under `position`, `None` outside the grid.
    fn cell_under(&self, position: gpui::Point<Pixels>) -> Option<(u16, u16)> {
        let geometry = self.geometry.get()?;
        Bounds::new(geometry.origin, geometry.size)
            .contains(&position)
            .then(|| self.cell_at(position))
            .flatten()
    }

    fn link_under(&self, position: gpui::Point<Pixels>) -> Option<Link> {
        let (col, row) = self.cell_under(position)?;
        self.terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .link_at(col, row)
    }

    fn update_hover_link(
        &mut self,
        modifiers: &gpui::Modifiers,
        position: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let link = link_modifier(modifiers, MACOS)
            .then(|| self.link_under(position))
            .flatten();
        if link != self.hover_link {
            self.hover_link = link;
            cx.notify();
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle);
        self.context_menu = None;
        if link_modifier(&event.modifiers, MACOS)
            && let Some(link) = self.link_under(event.position)
        {
            // Only validated http and https URLs reach this point.
            cx.open_url(&link.uri);
            cx.notify();
            return;
        }
        if let Some((col, row)) = self.cell_at(event.position) {
            let mut term = self.terminal.lock().unwrap_or_else(PoisonError::into_inner);
            term.clear_selection();
            term.start_selection_by(col, row, selection_kind(event.click_count));
            self.selecting = true;
        }
        cx.notify();
    }

    fn on_right_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle);
        self.context_menu = Some(event.position);
        cx.notify();
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_hover_link(&event.modifiers, window.mouse_position(), cx);
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.update_hover_link(&event.modifiers, event.position, cx);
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

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        let mods = Modifiers {
            ctrl: m.control,
            alt: m.alt,
            shift: m.shift,
        };
        if self.pending_paste.is_some() {
            // The paste dialog has the keyboard: nothing goes to the remote side.
            match keystroke.key.as_str() {
                "enter" => self.confirm_paste(cx),
                "escape" => self.cancel_paste(cx),
                _ => {}
            }
            cx.stop_propagation();
            return;
        }
        if self.context_menu.take().is_some() {
            cx.notify();
        }
        if let Some(shortcut) = shortcut_for(&keystroke.key, m, MACOS) {
            match shortcut {
                Shortcut::Copy => self.copy_selection(cx),
                Shortcut::Paste => self.paste(cx),
                Shortcut::SelectAll => self.select_all(cx),
                Shortcut::Find => self.open_search(window, cx),
            }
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
            let (_, rows) = self.laid_out_size();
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

#[allow(clippy::too_many_arguments)] // shortcut: plain parameters of one paint call; group them if it grows.
fn paint_snapshot(
    snapshot: &TerminalSnapshot,
    bounds: Bounds<Pixels>,
    geometry: Geometry,
    family: SharedString,
    focused: bool,
    link: Option<&Link>,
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

    if let Some(link) = link {
        let columns = f32::from(link.end_col.saturating_sub(link.start_col)) + 1.0;
        let underline = Bounds::new(
            point(
                bounds.left() + cw * f32::from(link.start_col),
                bounds.top() + lh * (f32::from(link.row) + 1.0) - px(2.0),
            ),
            size(cw * columns, px(1.0)),
        );
        window.paint_quad(fill(
            underline,
            theme::hsla_from_u32(snapshot.foreground.to_u32()),
        ));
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

        let link = self.hover_link.clone();
        let geometry_slot = Rc::clone(&self.geometry);
        let last_size = Rc::clone(&self.last_size);
        let services = self.services.clone();
        let session = self.session;
        let terminal_area = canvas(
            move |bounds, window, _cx| {
                let geometry = Geometry {
                    origin: bounds.origin,
                    size: bounds.size,
                    cell_width,
                    line_height,
                    font_size,
                };
                geometry_slot.set(Some(geometry));
                let (cols, rows) = geometry.cells();
                if last_size.get() != (cols, rows) {
                    // The engine resizes the grid and notifies the server. A
                    // refused size is sent again by a later frame: the one
                    // drawn when the session starts, or the next when busy.
                    match services
                        .sessions()
                        .send(session, EngineCommand::TerminalResize { cols, rows })
                    {
                        Ok(()) => last_size.set((cols, rows)),
                        Err(ManagerError::Busy) => window.request_animation_frame(),
                        Err(_) => {}
                    }
                }
                geometry
            },
            move |bounds, geometry, window, cx| {
                paint_snapshot(
                    &snapshot,
                    bounds,
                    geometry,
                    family,
                    focused,
                    link.as_ref(),
                    window,
                    cx,
                );
            },
        )
        .size_full();

        let terminal = div()
            .id(SharedString::from(format!("terminal-{}", self.session)))
            .debug_selector(|| "terminal-grid".into())
            .size_full()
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
            .when(self.hover_link.is_some(), |d| d.cursor_pointer())
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered && this.hover_link.take().is_some() {
                    cx.notify();
                }
            }))
            .child(terminal_area);

        let mut column = div().relative().flex_1().h_full().child(terminal);
        if let Some(bar) = &self.search {
            column = column.child(self.render_search_bar(bar, cx));
        }
        let mut root = div().relative().flex().flex_row().size_full().child(column);
        if let Some(panel) = &self.sftp {
            root = root.child(panel.clone());
        }
        if let Some(position) = self.context_menu {
            root = root.child(self.render_context_menu(position, cx));
        }
        if let Some(text) = &self.pending_paste {
            root = root.child(self.render_paste_dialog(text, cx));
        }
        root
    }
}

impl TerminalView {
    fn render_search_bar(&self, bar: &SearchBar, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("terminal-search")
            .debug_selector(|| "terminal-search".into())
            .absolute()
            .top_2()
            .right_4()
            .occlude()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .p_1()
            .rounded_md()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .text_color(theme::text())
            .on_key_down(cx.listener(Self::on_search_key_down))
            .child(div().w(px(220.0)).child(bar.input.clone()))
            .when(bar.no_match, |d| {
                d.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(t("No match")),
                )
            })
            .child(
                small_button("terminal-search-up", "↑")
                    .debug_selector(|| "terminal-search-up".into())
                    .tooltip(tooltip(t("Next match up (Enter)")))
                    .on_click(cx.listener(|this, _, _, cx| this.search_step(true, cx))),
            )
            .child(
                small_button("terminal-search-down", "↓")
                    .tooltip(tooltip(t("Next match down (Shift+Enter)")))
                    .on_click(cx.listener(|this, _, _, cx| this.search_step(false, cx))),
            )
            .child(
                small_button("terminal-search-close", "×")
                    .tooltip(tooltip(t("Close (Esc)")))
                    .on_click(cx.listener(|this, _, window, cx| this.close_search(window, cx))),
            )
    }

    fn render_context_menu(&self, position: gpui::Point<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let has_selection = self
            .terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .selection_text()
            .is_some();
        let copy_label = menu_label(t("Copy"), Shortcut::Copy);
        let copy = if has_selection {
            menu_item("terminal-menu-copy", copy_label, false)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    this.copy_selection(cx);
                    cx.notify();
                }))
                .into_any_element()
        } else {
            menu_item_disabled("terminal-menu-copy", copy_label).into_any_element()
        };
        let items = div()
            .id("terminal-menu")
            .debug_selector(|| "terminal-menu".into())
            .occlude()
            .flex()
            .flex_col()
            .w(px(220.0))
            .p_1()
            .rounded_lg()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.context_menu = None;
                cx.notify();
            }))
            .child(copy)
            .child(
                menu_item(
                    "terminal-menu-paste",
                    menu_label(t("Paste"), Shortcut::Paste),
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    this.paste(cx);
                    cx.notify();
                })),
            )
            .child(
                menu_item(
                    "terminal-menu-select-all",
                    menu_label(t("Select all"), Shortcut::SelectAll),
                    false,
                )
                .debug_selector(|| "terminal-menu-select-all".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    this.select_all(cx);
                })),
            )
            .child(
                menu_item(
                    "terminal-menu-find",
                    menu_label(t("Find…"), Shortcut::Find),
                    false,
                )
                .debug_selector(|| "terminal-menu-find".into())
                .on_click(cx.listener(|this, _, window, cx| this.open_search(window, cx))),
            );
        deferred(
            anchored()
                .position(position)
                .snap_to_window_with_margin(px(8.0))
                .child(items),
        )
        .with_priority(1)
        .into_any_element()
    }

    fn render_paste_dialog(&self, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let lines = multiline_paste(text).unwrap_or(1);
        let preview = paste_preview(text);
        let hidden = lines.saturating_sub(preview.len());
        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_sm().text_center().child(tn(
                "The clipboard text has {count} line. Each line break can run a command.",
                "The clipboard text has {count} lines. Each line break can run a command.",
                lines,
                &[],
            )))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .p_2()
                    .rounded_md()
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .font_family(theme::mono_font_family())
                    .text_xs()
                    .children(
                        preview
                            .into_iter()
                            .map(|line| div().whitespace_nowrap().overflow_hidden().child(line)),
                    )
                    .when(hidden > 0, |d| {
                        d.child(div().text_color(theme::muted()).child(tn(
                            "… and {count} more line",
                            "… and {count} more lines",
                            hidden,
                            &[],
                        )))
                    }),
            )
            .child(
                actions_row()
                    .child(
                        button("paste-confirm", t("Paste"), true)
                            .debug_selector(|| "paste-confirm".into())
                            .on_click(cx.listener(|this, _, _, cx| this.confirm_paste(cx))),
                    )
                    .child(
                        button("paste-cancel", t("Cancel"), false)
                            .debug_selector(|| "paste-cancel".into())
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_paste(cx))),
                    ),
            );
        plain_modal(t("Paste several lines?"), body.into_any_element())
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

    fn keys(control: bool, platform: bool, shift: bool, alt: bool) -> gpui::Modifiers {
        gpui::Modifiers {
            control,
            platform,
            shift,
            alt,
            ..Default::default()
        }
    }

    #[test]
    fn shortcuts_follow_the_platform() {
        let cmd = keys(false, true, false, false);
        let ctrl_shift = keys(true, false, true, false);
        let ctrl = keys(true, false, false, false);
        // macOS: Cmd shortcuts, and Ctrl+Shift+C/V kept.
        assert_eq!(shortcut_for("c", &cmd, true), Some(Shortcut::Copy));
        assert_eq!(shortcut_for("v", &cmd, true), Some(Shortcut::Paste));
        assert_eq!(shortcut_for("a", &cmd, true), Some(Shortcut::SelectAll));
        assert_eq!(shortcut_for("f", &cmd, true), Some(Shortcut::Find));
        assert_eq!(shortcut_for("c", &ctrl_shift, true), Some(Shortcut::Copy));
        assert_eq!(shortcut_for("V", &ctrl_shift, true), Some(Shortcut::Paste));
        // Ctrl+Shift+F is left to the remote side on macOS.
        assert_eq!(shortcut_for("f", &ctrl_shift, true), None);
        // Elsewhere: Ctrl+Shift only; Cmd/Windows key does nothing.
        assert_eq!(shortcut_for("c", &ctrl_shift, false), Some(Shortcut::Copy));
        assert_eq!(shortcut_for("v", &ctrl_shift, false), Some(Shortcut::Paste));
        assert_eq!(shortcut_for("f", &ctrl_shift, false), Some(Shortcut::Find));
        assert_eq!(shortcut_for("c", &cmd, false), None);
        assert_eq!(shortcut_for("a", &ctrl_shift, false), None);
        // Plain Ctrl letters always reach the remote side.
        for macos in [true, false] {
            for key in ["c", "v", "a", "f"] {
                assert_eq!(shortcut_for(key, &ctrl, macos), None);
            }
            assert_eq!(shortcut_for("c", &keys(false, true, true, false), macos), None);
            // AltGr (Ctrl+Alt) with Shift types characters.
            assert_eq!(shortcut_for("c", &keys(true, false, true, true), macos), None);
        }
    }

    #[test]
    fn shortcut_labels_follow_the_platform() {
        assert_eq!(shortcut_label_for(Shortcut::Copy, true), Some("Cmd+C"));
        assert_eq!(shortcut_label_for(Shortcut::Paste, false), Some("Ctrl+Shift+V"));
        assert_eq!(shortcut_label_for(Shortcut::Find, false), Some("Ctrl+Shift+F"));
        assert_eq!(shortcut_label_for(Shortcut::SelectAll, false), None);
        let copy = menu_label("Copy", Shortcut::Copy);
        assert_eq!(
            copy,
            if MACOS {
                "Copy  (Cmd+C)"
            } else {
                "Copy  (Ctrl+Shift+C)"
            }
        );
    }

    #[test]
    fn links_open_with_the_platform_modifier() {
        assert!(link_modifier(&keys(false, true, false, false), true));
        assert!(!link_modifier(&keys(true, false, false, false), true));
        assert!(link_modifier(&keys(true, false, false, false), false));
        assert!(link_modifier(&keys(true, false, true, false), false));
        assert!(!link_modifier(&keys(false, true, false, false), false));
        assert!(!link_modifier(&keys(false, false, false, false), false));
    }

    #[test]
    fn click_count_picks_the_selection_kind() {
        assert_eq!(selection_kind(1), SelectionKind::Cells);
        assert_eq!(selection_kind(2), SelectionKind::Word);
        assert_eq!(selection_kind(3), SelectionKind::Line);
        assert_eq!(selection_kind(7), SelectionKind::Line);
    }

    #[test]
    fn line_breaks_make_a_paste_ask_first() {
        assert_eq!(multiline_paste("ls -la"), None);
        assert_eq!(multiline_paste(""), None);
        assert_eq!(multiline_paste("ls\n"), Some(1));
        assert_eq!(multiline_paste("ls\r"), Some(1));
        assert_eq!(multiline_paste("a\r\nb"), Some(2));
        assert_eq!(multiline_paste("a\nb\rc\r\n"), Some(3));
        assert_eq!(multiline_paste("\n\n"), Some(2));
    }

    #[test]
    fn paste_preview_is_bounded_and_visible() {
        let text = format!("one\ttab\x1b[31m\r\n{}\nthree\nfour\nfive\nsix", "x".repeat(500));
        let preview = paste_preview(&text);
        assert_eq!(preview.len(), PREVIEW_LINES);
        assert_eq!(preview[0], "one tab\u{fffd}[31m");
        assert_eq!(preview[1].chars().count(), PREVIEW_LINE_CHARS + 1);
        assert!(preview[1].ends_with('…'));
        assert_eq!(preview[4], "five");
        assert_eq!(paste_preview("a\u{202e}b\u{200b}c\nx")[0], "a\u{fffd}b\u{fffd}c");
    }

    #[test]
    fn other_keystrokes_go_to_the_remote_side() {
        assert_eq!(zoomed_size("=", &mods(false, false, false), 14.0), None);
        assert_eq!(zoomed_size("-", &mods(true, true, false), 14.0), None);
        assert_eq!(zoomed_size("=", &mods(true, false, true), 14.0), None);
        assert_eq!(zoomed_size("c", &mods(true, false, false), 14.0), None);
    }
}
