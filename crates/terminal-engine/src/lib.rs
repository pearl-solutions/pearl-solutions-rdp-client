//! Terminal emulation state, independent of the transport and of the UI.
//!
//! [`TerminalEmulator`] wraps `alacritty_terminal` (VT parser and grid). The
//! SSH engine feeds it remote output; the UI reads [`TerminalSnapshot`]s and
//! sends keyboard input encoded with [`input::encode_key`].
//!
//! Security notes:
//! * OSC 52 clipboard access is disabled: a remote program cannot read or
//!   write the local clipboard.
//! * Title changes are sanitized and bounded.
//! * Automatic responses (device status reports...) are bounded per call.

pub mod input;
pub mod links;
mod palette;

use std::cell::RefCell;
use std::sync::{Arc, Mutex, PoisonError};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};

pub use palette::Rgb;

/// Minimum number of columns.
pub const MIN_COLS: u16 = 2;
/// Minimum number of rows.
pub const MIN_ROWS: u16 = 1;
/// Maximum number of columns or rows accepted for a resize.
pub const MAX_DIMENSION: u16 = 1000;
/// Maximum length of a window title, in characters.
pub const MAX_TITLE_CHARS: usize = 256;
/// Maximum number of response bytes produced by a single `feed` call.
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// Longest search query, in characters.
pub const MAX_SEARCH_CHARS: usize = 256;
/// Most search matches highlighted in one snapshot.
pub const MAX_HIGHLIGHTED_MATCHES: usize = 1000;
/// Background of search matches other than the current one (the current
/// match is the selection).
const SEARCH_MATCH_BG: Rgb = Rgb {
    r: 0xe5,
    g: 0xc0,
    b: 0x7b,
};
const SEARCH_MATCH_FG: Rgb = Rgb { r: 0, g: 0, b: 0 };

#[derive(Default)]
struct PendingEffects {
    responses: Vec<u8>,
    title: Option<String>,
    bell: bool,
}

#[derive(Clone)]
struct Listener {
    pending: Arc<Mutex<PendingEffects>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            Event::PtyWrite(text) => {
                if pending.responses.len() + text.len() <= MAX_RESPONSE_BYTES {
                    pending.responses.extend_from_slice(text.as_bytes());
                }
            }
            Event::Title(title) => pending.title = Some(sanitize_title(&title)),
            Event::ResetTitle => pending.title = Some(String::new()),
            Event::Bell => pending.bell = true,
            // Clipboard access from the remote side is refused; colour and
            // size queries are not answered (they would leak local state for
            // little benefit). Other events only concern alacritty's own UI.
            _ => {}
        }
    }
}

fn sanitize_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE_CHARS)
        .collect()
}

#[derive(Debug, Clone, Copy)]
struct TermSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Side effects produced while processing remote output.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TerminalEffects {
    /// Bytes the terminal must send back to the remote side (e.g. cursor
    /// position reports).
    pub responses: Vec<u8>,
    /// New title, if it changed (empty string means "reset").
    pub title: Option<String>,
    /// Whether the bell rang.
    pub bell: bool,
}

/// Input-related terminal modes, used to encode keys.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct InputMode {
    /// DECCKM: cursor keys send application sequences.
    pub app_cursor: bool,
    /// Bracketed paste mode is enabled.
    pub bracketed_paste: bool,
    /// The alternate screen is active.
    pub alt_screen: bool,
}

/// Style of a run of cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellStyle {
    /// Foreground colour.
    pub fg: Rgb,
    /// Background colour.
    pub bg: Rgb,
    /// Bold text.
    pub bold: bool,
    /// Italic text.
    pub italic: bool,
    /// Underlined text.
    pub underline: bool,
    /// Struck-out text.
    pub strikeout: bool,
}

/// A run of text sharing one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledRun {
    /// Text of the run.
    pub text: String,
    /// Number of terminal columns covered by the run.
    pub columns: usize,
    /// Style.
    pub style: CellStyle,
}

/// One visible line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapshotLine {
    /// Runs, left to right. Their column counts add up to the width.
    pub runs: Vec<StyledRun>,
}

impl SnapshotLine {
    /// Concatenated text of the line.
    pub fn text(&self) -> String {
        self.runs.iter().map(|run| run.text.as_str()).collect()
    }
}

/// Immutable copy of the visible terminal content, cheap enough to build
/// once per rendered frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    /// Number of columns.
    pub cols: u16,
    /// Number of rows.
    pub rows: u16,
    /// Visible lines, top to bottom.
    pub lines: Vec<SnapshotLine>,
    /// Cursor position `(column, row)` when visible.
    pub cursor: Option<(u16, u16)>,
    /// Default background colour.
    pub background: Rgb,
    /// Default foreground colour.
    pub foreground: Rgb,
    /// Cursor colour.
    pub cursor_color: Rgb,
    /// Number of lines scrolled back from the bottom.
    pub display_offset: usize,
}

/// How a mouse selection grows.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    /// Cell by cell (single click).
    #[default]
    Cells,
    /// Word by word (double click).
    Word,
    /// Line by line (triple click).
    Line,
}

/// A link under a viewport cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// Validated `http` or `https` URL.
    pub uri: String,
    /// Viewport row.
    pub row: u16,
    /// First column.
    pub start_col: u16,
    /// Last column (inclusive).
    pub end_col: u16,
}

/// Terminal emulator state for one session.
pub struct TerminalEmulator {
    term: Term<Listener>,
    parser: Processor,
    pending: Arc<Mutex<PendingEffects>>,
    size: TermSize,
    title: String,
    /// Active scrollback search. In a cell because highlighting in
    /// [`Self::snapshot`] needs the DFA caches mutably.
    search: RefCell<Option<RegexSearch>>,
}

impl std::fmt::Debug for TerminalEmulator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print terminal content.
        f.debug_struct("TerminalEmulator")
            .field("cols", &self.size.cols)
            .field("rows", &self.size.rows)
            .finish_non_exhaustive()
    }
}

/// Clamps a requested size to the supported range.
pub fn clamp_size(cols: u16, rows: u16) -> (u16, u16) {
    (
        cols.clamp(MIN_COLS, MAX_DIMENSION),
        rows.clamp(MIN_ROWS, MAX_DIMENSION),
    )
}

impl TerminalEmulator {
    /// Creates an emulator with the given size and scrollback (lines).
    pub fn new(cols: u16, rows: u16, scrollback_lines: usize) -> Self {
        let (cols, rows) = clamp_size(cols, rows);
        let size = TermSize {
            cols: usize::from(cols),
            rows: usize::from(rows),
        };
        let pending = Arc::new(Mutex::new(PendingEffects::default()));
        let config = Config {
            scrolling_history: scrollback_lines.min(100_000),
            osc52: Osc52::Disabled,
            kitty_keyboard: false,
            ..Config::default()
        };
        let listener = Listener {
            pending: Arc::clone(&pending),
        };
        Self {
            term: Term::new(config, &size, listener),
            parser: Processor::new(),
            pending,
            size,
            title: String::new(),
            search: RefCell::new(None),
        }
    }

    /// Processes output received from the remote side.
    pub fn feed(&mut self, bytes: &[u8]) -> TerminalEffects {
        self.parser.advance(&mut self.term, bytes);
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let effects = TerminalEffects {
            responses: std::mem::take(&mut pending.responses),
            title: pending.title.take(),
            bell: std::mem::take(&mut pending.bell),
        };
        if let Some(title) = &effects.title {
            self.title.clone_from(title);
        }
        effects
    }

    /// Current size `(cols, rows)`.
    pub fn size(&self) -> (u16, u16) {
        // Sizes are clamped to MAX_DIMENSION, so they fit in u16.
        (
            u16::try_from(self.size.cols).unwrap_or(MAX_DIMENSION),
            u16::try_from(self.size.rows).unwrap_or(MAX_DIMENSION),
        )
    }

    /// Resizes the grid. Returns the clamped size actually applied, or
    /// `None` when the size did not change.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Option<(u16, u16)> {
        let (cols, rows) = clamp_size(cols, rows);
        let new_size = TermSize {
            cols: usize::from(cols),
            rows: usize::from(rows),
        };
        if new_size.cols == self.size.cols && new_size.rows == self.size.rows {
            return None;
        }
        self.size = new_size;
        self.term.resize(new_size);
        Some((cols, rows))
    }

    /// Current window title (sanitized).
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Input modes used to encode keys and pastes.
    pub fn input_mode(&self) -> InputMode {
        let mode = self.term.mode();
        InputMode {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
        }
    }

    /// Scrolls the viewport by `lines` (positive = towards history).
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    /// Returns the viewport to the bottom (live output).
    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    fn viewport_point(&self, col: u16, row: u16) -> Point {
        let offset = i32::try_from(self.term.grid().display_offset()).unwrap_or(i32::MAX);
        let max_col = self.size.cols.saturating_sub(1);
        let max_row = i32::try_from(self.size.rows.saturating_sub(1)).unwrap_or(0);
        let row = i32::from(row).min(max_row);
        Point::new(Line(row - offset), Column(usize::from(col).min(max_col)))
    }

    /// Starts a selection at a viewport cell.
    pub fn start_selection(&mut self, col: u16, row: u16) {
        self.start_selection_by(col, row, SelectionKind::Cells);
    }

    /// Starts a selection at a viewport cell that grows by `kind`: a word
    /// or a line is selected at once.
    pub fn start_selection_by(&mut self, col: u16, row: u16, kind: SelectionKind) {
        let point = self.viewport_point(col, row);
        let ty = match kind {
            SelectionKind::Cells => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(ty, point, Side::Left));
    }

    /// Selects the whole scrollback and screen.
    pub fn select_all(&mut self) {
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        let mut selection = Selection::new(SelectionType::Lines, start, Side::Left);
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
    }

    /// Extends the current selection to a viewport cell.
    pub fn update_selection(&mut self, col: u16, row: u16) {
        let point = self.viewport_point(col, row);
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, Side::Right);
        }
    }

    /// Clears the selection.
    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    /// Text of the current selection, if any.
    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string().filter(|text| !text.is_empty())
    }

    /// Starts searching the scrollback for `query`: plain text, case
    /// insensitive. Returns `false` (and stops searching) when the query is
    /// empty, longer than [`MAX_SEARCH_CHARS`] or cannot be compiled.
    pub fn set_search(&mut self, query: &str) -> bool {
        let regex = (!query.is_empty() && query.chars().count() <= MAX_SEARCH_CHARS)
            .then(|| RegexSearch::new(&format!("(?i){}", escape_regex(query))).ok())
            .flatten();
        let active = regex.is_some();
        *self.search.get_mut() = regex;
        active
    }

    /// Stops searching; the current match stays selected.
    pub fn clear_search(&mut self) {
        *self.search.get_mut() = None;
    }

    /// Selects the next match above the selection (`upwards`, towards
    /// older output) or below it, wrapping around, and scrolls to it.
    /// Without a selection, starts from the bottom (upwards) or the top.
    /// Returns `false` when nothing matches.
    pub fn search_step(&mut self, upwards: bool) -> bool {
        let term = &self.term;
        let Some(regex) = self.search.get_mut().as_mut() else {
            return false;
        };
        let current = term.selection.as_ref().and_then(|s| s.to_range(term));
        let (origin, direction) = match (current, upwards) {
            (Some(range), true) => (range.start.sub(term, Boundary::None, 1), Direction::Left),
            (Some(range), false) => (range.end.add(term, Boundary::None, 1), Direction::Right),
            (None, true) => (
                Point::new(term.bottommost_line(), term.last_column()),
                Direction::Left,
            ),
            (None, false) => (Point::new(term.topmost_line(), Column(0)), Direction::Right),
        };
        // The scrollback (at most 100,000 lines) bounds the search.
        let Some(found) = term.search_next(regex, origin, direction, Side::Left, None) else {
            return false;
        };
        let mut selection = Selection::new(SelectionType::Simple, *found.start(), Side::Left);
        selection.update(*found.end(), Side::Right);
        self.term.selection = Some(selection);
        self.term.scroll_to_point(*found.start());
        true
    }

    /// Matches of the active search in the viewport, in order.
    fn visible_matches(&self) -> Vec<Match> {
        let Ok(mut search) = self.search.try_borrow_mut() else {
            return Vec::new();
        };
        let Some(regex) = search.as_mut() else {
            return Vec::new();
        };
        let offset = i32::try_from(self.term.grid().display_offset()).unwrap_or(i32::MAX);
        let rows = i32::try_from(self.size.rows).unwrap_or(i32::MAX);
        let start = Point::new(Line(-offset), Column(0));
        let end = Point::new(Line(rows - 1 - offset), self.term.last_column());
        RegexIter::new(start, end, Direction::Right, &self.term, regex)
            .take(MAX_HIGHLIGHTED_MATCHES)
            .collect()
    }

    /// The `http`/`https` link under a viewport cell: an OSC 8 hyperlink
    /// or a URL in the text of that line.
    pub fn link_at(&self, col: u16, row: u16) -> Option<Link> {
        // `viewport_point` clamps: a click beside the grid is not on a link.
        if usize::from(col) >= self.size.cols || usize::from(row) >= self.size.rows {
            return None;
        }
        let point = self.viewport_point(col, row);
        let line = &self.term.grid()[point.line];
        let cols = self.size.cols;
        let to_u16 = |c: usize| u16::try_from(c).unwrap_or(u16::MAX);
        if let Some(link) = line[point.column].hyperlink() {
            let same = |c: usize| line[Column(c)].hyperlink().as_ref() == Some(&link);
            let start = (0..point.column.0).rev().take_while(|&c| same(c)).last();
            let end = (point.column.0 + 1..cols).take_while(|&c| same(c)).last();
            return links::is_web_url(link.uri()).then(|| Link {
                uri: link.uri().to_owned(),
                row,
                start_col: to_u16(start.unwrap_or(point.column.0)),
                end_col: to_u16(end.unwrap_or(point.column.0)),
            });
        }
        // shortcut: a URL wrapped over two lines is not joined (refused
        // below); read the neighbouring lines if users ask for it.
        let mut chars = Vec::with_capacity(cols);
        let mut columns = Vec::with_capacity(cols);
        for c in 0..cols {
            let cell = &line[Column(c)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            chars.push(if cell.c == '\0' { ' ' } else { cell.c });
            columns.push(c);
        }
        let index = columns.iter().rposition(|&c| c <= point.column.0)?;
        let range = links::url_at(&chars, index)?;
        // A URL cut by a line wrap would open truncated: refuse it.
        let wrapped_from_above = point.line > self.term.topmost_line()
            && self.term.grid()[point.line - 1i32][self.term.last_column()]
                .flags
                .contains(Flags::WRAPLINE);
        let wraps_below = line[self.term.last_column()].flags.contains(Flags::WRAPLINE);
        if (range.start == 0 && wrapped_from_above) || (range.end == chars.len() && wraps_below) {
            return None;
        }
        Some(Link {
            uri: chars[range.clone()].iter().collect(),
            row,
            start_col: to_u16(columns[range.start]),
            end_col: to_u16(columns[range.end - 1]),
        })
    }

    /// Builds a snapshot of the visible content.
    pub fn snapshot(&self) -> TerminalSnapshot {
        let content = self.term.renderable_content();
        let colors = content.colors;
        let foreground = palette::resolve(Color::Named(NamedColor::Foreground), colors);
        let background = palette::resolve(Color::Named(NamedColor::Background), colors);
        let cursor_color = palette::resolve(Color::Named(NamedColor::Cursor), colors);
        let display_offset = content.display_offset;
        let offset = i32::try_from(display_offset).unwrap_or(i32::MAX);
        let selection = content.selection;
        let matches = self.visible_matches();
        let mut next_match = 0;

        let rows = self.size.rows;
        let mut lines: Vec<SnapshotLine> = vec![SnapshotLine::default(); rows];

        for indexed in content.display_iter {
            let cell = indexed.cell;
            let Ok(row) = usize::try_from(indexed.point.line.0 + offset) else {
                continue;
            };
            let Some(line) = lines.get_mut(row) else {
                continue;
            };
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let mut fg = palette::resolve(cell.fg, colors);
            let mut bg = palette::resolve(cell.bg, colors);
            if cell.flags.contains(Flags::DIM) {
                fg = fg.dimmed();
            }
            let mut inverse = cell.flags.contains(Flags::INVERSE);
            let selected = selection.is_some_and(|range| range.contains(indexed.point));
            if selected {
                inverse = !inverse;
            }
            if inverse {
                std::mem::swap(&mut fg, &mut bg);
            }
            while matches.get(next_match).is_some_and(|m| *m.end() < indexed.point) {
                next_match += 1;
            }
            if !selected
                && matches
                    .get(next_match)
                    .is_some_and(|m| m.contains(&indexed.point))
            {
                fg = SEARCH_MATCH_FG;
                bg = SEARCH_MATCH_BG;
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            let style = CellStyle {
                fg,
                bg,
                bold: cell.flags.contains(Flags::BOLD),
                italic: cell.flags.contains(Flags::ITALIC),
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                strikeout: cell.flags.contains(Flags::STRIKEOUT),
            };
            let columns = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let ch = if cell.c == '\0' { ' ' } else { cell.c };
            // Wide characters get a run of their own so that every other
            // run is exactly one column per character (grid alignment).
            let mergeable = columns == 1;
            match line.runs.last_mut() {
                Some(run) if mergeable && run.style == style && run.columns == run.text.chars().count() => {
                    run.text.push(ch);
                    run.columns += columns;
                }
                _ => line.runs.push(StyledRun {
                    text: ch.to_string(),
                    columns,
                    style,
                }),
            }
            if let (Some(zerowidth), Some(run)) = (cell.zerowidth(), line.runs.last_mut()) {
                run.text
                    .extend(zerowidth.iter().copied().filter(|c| !c.is_control()));
            }
        }

        let cursor_visible = display_offset == 0
            && content.mode.contains(TermMode::SHOW_CURSOR)
            && content.cursor.point.line.0 >= 0;
        let cursor = if cursor_visible {
            let col = u16::try_from(content.cursor.point.column.0).ok();
            let row = u16::try_from(content.cursor.point.line.0).ok();
            col.zip(row)
        } else {
            None
        };

        let (cols, rows) = self.size();
        TerminalSnapshot {
            cols,
            rows,
            lines,
            cursor,
            background,
            foreground,
            cursor_color,
            display_offset,
        }
    }
}

/// Escapes the regex syntax in `text` so it is searched literally.
fn escape_regex(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(term: &TerminalEmulator, row: usize) -> String {
        term.snapshot().lines[row].text().trim_end().to_owned()
    }

    #[test]
    fn plain_text_is_rendered() {
        let mut term = TerminalEmulator::new(20, 5, 100);
        term.feed(b"hello\r\nworld");
        assert_eq!(text_of(&term, 0), "hello");
        assert_eq!(text_of(&term, 1), "world");
        assert_eq!(term.snapshot().cursor, Some((5, 1)));
    }

    #[test]
    fn utf8_split_across_feeds_is_decoded() {
        let mut term = TerminalEmulator::new(20, 2, 0);
        let bytes = "é€".as_bytes();
        term.feed(&bytes[..1]);
        term.feed(&bytes[1..3]);
        term.feed(&bytes[3..]);
        assert_eq!(text_of(&term, 0), "é€");
    }

    #[test]
    fn sgr_colors_are_resolved() {
        let mut term = TerminalEmulator::new(20, 2, 0);
        term.feed(b"\x1b[31mR\x1b[38;2;1;2;3mT\x1b[0mN");
        let snap = term.snapshot();
        let runs = &snap.lines[0].runs;
        assert_eq!(runs[0].text, "R");
        assert_eq!(runs[0].style.fg, palette::ANSI[1]);
        assert_eq!(runs[1].text, "T");
        assert_eq!(runs[1].style.fg, Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(runs[2].style.fg, snap.foreground);
    }

    #[test]
    fn line_columns_add_up_to_width() {
        let mut term = TerminalEmulator::new(10, 2, 0);
        term.feed("a漢b".as_bytes());
        let snap = term.snapshot();
        let total: usize = snap.lines[0].runs.iter().map(|r| r.columns).sum();
        assert_eq!(total, 10);
        assert!(snap.lines[0].text().starts_with("a漢b"));
        // The wide character is isolated in its own two-column run.
        assert_eq!(snap.lines[0].runs[1].text, "漢");
        assert_eq!(snap.lines[0].runs[1].columns, 2);
        assert_eq!(snap.lines[0].runs[0].text, "a");
    }

    #[test]
    fn device_status_report_produces_response() {
        let mut term = TerminalEmulator::new(20, 5, 0);
        let effects = term.feed(b"ab\x1b[6n");
        assert_eq!(effects.responses, b"\x1b[1;3R");
    }

    #[test]
    fn title_is_sanitized_and_bounded() {
        let mut term = TerminalEmulator::new(20, 5, 0);
        let long = "t".repeat(1000);
        let effects = term.feed(format!("\x1b]0;{long}\x07").as_bytes());
        assert_eq!(effects.title.as_deref().map(str::len), Some(MAX_TITLE_CHARS));
        assert_eq!(term.title().len(), MAX_TITLE_CHARS);
    }

    #[test]
    fn bell_is_reported() {
        let mut term = TerminalEmulator::new(20, 5, 0);
        assert!(term.feed(b"\x07").bell);
        assert!(!term.feed(b"x").bell);
    }

    #[test]
    fn osc52_clipboard_requests_are_ignored() {
        let mut term = TerminalEmulator::new(20, 5, 0);
        // Write request ("c" clipboard, base64 "secret") and read request.
        let effects = term.feed(b"\x1b]52;c;c2VjcmV0\x07\x1b]52;c;?\x07");
        assert!(effects.responses.is_empty());
    }

    #[test]
    fn scrollback_is_bounded() {
        let mut term = TerminalEmulator::new(10, 2, 3);
        for i in 0..50 {
            term.feed(format!("line{i}\r\n").as_bytes());
        }
        term.scroll(1000);
        let snap = term.snapshot();
        assert_eq!(snap.display_offset, 3);
        assert_eq!(snap.cursor, None);
        term.scroll_to_bottom();
        assert_eq!(term.snapshot().display_offset, 0);
    }

    #[test]
    fn resize_is_clamped_and_idempotent() {
        let mut term = TerminalEmulator::new(80, 24, 0);
        assert_eq!(term.resize(80, 24), None);
        assert_eq!(term.resize(0, 0), Some((MIN_COLS, MIN_ROWS)));
        assert_eq!(
            term.resize(u16::MAX, u16::MAX),
            Some((MAX_DIMENSION, MAX_DIMENSION))
        );
        assert_eq!(term.snapshot().lines.len(), usize::from(MAX_DIMENSION));
    }

    #[test]
    fn selection_extracts_text() {
        let mut term = TerminalEmulator::new(20, 3, 0);
        term.feed(b"hello world");
        term.start_selection(0, 0);
        term.update_selection(4, 0);
        assert_eq!(term.selection_text().as_deref(), Some("hello"));
        term.clear_selection();
        assert_eq!(term.selection_text(), None);
    }

    #[test]
    fn double_and_triple_clicks_select_words_and_lines() {
        let mut term = TerminalEmulator::new(30, 3, 0);
        term.feed(b"ls -la /tmp/x (dir) end\r\nnext line");
        let select = |term: &mut TerminalEmulator, col, kind| {
            term.start_selection_by(col, 0, kind);
            term.selection_text()
        };
        assert_eq!(select(&mut term, 1, SelectionKind::Word).as_deref(), Some("ls"));
        assert_eq!(select(&mut term, 3, SelectionKind::Word).as_deref(), Some("-la"));
        assert_eq!(
            select(&mut term, 9, SelectionKind::Word).as_deref(),
            Some("/tmp/x")
        );
        // Brackets end a word.
        assert_eq!(select(&mut term, 15, SelectionKind::Word).as_deref(), Some("dir"));
        assert_eq!(
            select(&mut term, 0, SelectionKind::Line).as_deref(),
            Some("ls -la /tmp/x (dir) end\n")
        );
        // Dragging a word selection extends it word by word.
        term.start_selection_by(1, 0, SelectionKind::Word);
        term.update_selection(5, 1);
        assert_eq!(
            term.selection_text().as_deref(),
            Some("ls -la /tmp/x (dir) end\nnext line")
        );
        term.select_all();
        // The third, empty row ends with its own line break.
        assert_eq!(
            term.selection_text().as_deref(),
            Some("ls -la /tmp/x (dir) end\nnext line\n\n")
        );
    }

    #[test]
    fn search_finds_matches_across_the_scrollback_and_wraps() {
        let mut term = TerminalEmulator::new(20, 3, 100);
        for i in 0..30 {
            term.feed(format!("line {i}\r\n").as_bytes());
        }
        term.feed(b"Needle a.b");
        assert!(term.set_search("LINE 1"));
        let current = |term: &TerminalEmulator| {
            let range = term.term.selection.as_ref().and_then(|s| s.to_range(&term.term));
            range.map(|r| r.start.line)
        };
        // Upwards from the bottom: line 19 first ("line 1" matches in it).
        assert!(term.search_step(true));
        assert_eq!(term.selection_text().as_deref(), Some("line 1"));
        assert!(term.snapshot().display_offset > 0, "scrolled to the match");
        let mut seen = vec![current(&term)];
        for _ in 0..11 {
            assert!(term.search_step(true));
            seen.push(current(&term));
        }
        // Eleven matches (lines 1 and 10..=19), then back to the first.
        assert_eq!(seen[11], seen[0]);
        let mut distinct = seen[..11].to_vec();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), 11);
        assert!(seen.windows(2).take(9).all(|w| w[1] < w[0]), "upwards: {seen:?}");
        // Downwards goes back.
        assert!(term.search_step(false));
        assert_eq!(current(&term), seen[10]);
        // Plain text: regex syntax is literal.
        assert!(term.set_search("a.b"));
        term.clear_selection();
        assert!(term.search_step(true));
        assert_eq!(term.selection_text().as_deref(), Some("a.b"));
        assert!(term.set_search("a+b"));
        assert!(!term.search_step(true));
        assert!(term.set_search("-l~&# ]"), "escaped syntax compiles");
        assert!(term.set_search("(["));
        assert!(!term.search_step(false));
        // Case insensitive whatever the case of the query.
        assert!(term.set_search("needle"));
        assert!(term.search_step(false));
        assert_eq!(term.selection_text().as_deref(), Some("Needle"));
    }

    #[test]
    fn search_is_bounded_and_highlighted() {
        let mut term = TerminalEmulator::new(20, 3, 10);
        term.feed(b"xx yy xx");
        assert!(!term.set_search(""));
        assert!(!term.search_step(true));
        assert!(!term.set_search(&"x".repeat(MAX_SEARCH_CHARS + 1)));
        assert!(term.set_search(&"x".repeat(2)));
        let snap = term.snapshot();
        let highlighted: Vec<bool> = snap.lines[0]
            .runs
            .iter()
            .flat_map(|run| run.text.chars().map(move |_| run.style.bg == SEARCH_MATCH_BG))
            .take(8)
            .collect();
        assert_eq!(highlighted, [true, true, false, false, false, false, true, true]);
        // The current match (the last one, searching upwards) is the
        // selection, shown inverted.
        assert!(term.search_step(true));
        let snap = term.snapshot();
        let bg: Vec<Rgb> = snap.lines[0]
            .runs
            .iter()
            .flat_map(|run| run.text.chars().map(move |_| run.style.bg))
            .collect();
        assert_eq!(&bg[..2], [SEARCH_MATCH_BG; 2]);
        assert_eq!(&bg[6..8], [snap.foreground; 2]);
        term.clear_search();
        assert!(!term.search_step(true));
        assert_eq!(term.selection_text().as_deref(), Some("xx"));
        assert!(
            term.snapshot().lines[0]
                .runs
                .iter()
                .all(|r| r.style.bg != SEARCH_MATCH_BG)
        );
        // Many matches: highlighting stops at the bound without failing.
        let mut term = TerminalEmulator::new(1000, 3, 0);
        term.feed("a".repeat(3000).as_bytes());
        assert!(term.set_search("a"));
        assert_eq!(term.visible_matches().len(), MAX_HIGHLIGHTED_MATCHES);
    }

    #[test]
    fn links_are_found_in_text_and_osc8() {
        let mut term = TerminalEmulator::new(60, 3, 0);
        term.feed("漢 see https://example.test/a). file:///etc\r\n".as_bytes());
        term.feed(b"\x1b]8;;https://example.test/doc\x1b\\docs\x1b]8;;\x1b\\ ");
        term.feed(b"\x1b]8;;file:///etc/passwd\x1b\\bad\x1b]8;;\x1b\\");
        let link = term.link_at(10, 0).expect("text link");
        assert_eq!(link.uri, "https://example.test/a");
        // The wide character takes two columns.
        assert_eq!((link.row, link.start_col, link.end_col), (0, 7, 28));
        assert_eq!(term.link_at(29, 0), None);
        assert_eq!(term.link_at(35, 0), None);
        let link = term.link_at(2, 1).expect("OSC 8 link");
        assert_eq!(link.uri, "https://example.test/doc");
        assert_eq!((link.start_col, link.end_col), (0, 3));
        assert_eq!(term.link_at(6, 1), None, "other schemes are refused");
        assert_eq!(term.link_at(4, 1), None);
        // Beside the grid (clamped cells) is not on a link.
        assert_eq!(term.link_at(60, 0), None);
        assert_eq!(term.link_at(10, 3), None);
        // A URL cut by a line wrap is refused on both lines.
        let mut term = TerminalEmulator::new(20, 3, 0);
        term.feed(b"x https://example.test/long/path");
        assert_eq!(term.link_at(5, 0), None);
        assert_eq!(term.link_at(2, 1), None);
        let mut term = TerminalEmulator::new(30, 3, 0);
        term.feed(b"x https://example.test/ok");
        assert!(term.link_at(5, 0).is_some());
    }

    #[test]
    fn modes_are_reported() {
        let mut term = TerminalEmulator::new(20, 3, 0);
        assert_eq!(term.input_mode(), InputMode::default());
        term.feed(b"\x1b[?1h\x1b[?2004h\x1b[?1049h");
        let mode = term.input_mode();
        assert!(mode.app_cursor && mode.bracketed_paste && mode.alt_screen);
    }

    #[test]
    fn malformed_sequences_do_not_panic() {
        let mut term = TerminalEmulator::new(20, 3, 10);
        let mut garbage = Vec::new();
        for i in 0..20_000u32 {
            garbage.push((i.wrapping_mul(2_654_435_761) >> 24) as u8);
        }
        garbage.extend_from_slice(b"\x1b[99999999999;99999999999H\x1b[?9999999h\x1b]");
        term.feed(&garbage);
        let _ = term.snapshot();
    }
}
