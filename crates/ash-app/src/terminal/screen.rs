//! The PTY only talks to Alacritty. Browsers receive synthesized display commands,
//! not PTY bytes, so replay cannot run a query or a clipboard operation.

use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    grid::{Dimensions, Grid, GridCell, Row},
    index::{Line, Point},
    term::{
        cell::{Cell, Flags},
        color::Colors,
        Config, Osc52, Term, TermMode,
    },
    vte::ansi::{Color, CursorShape, CursorStyle, NamedColor, Processor, Rgb, Timeout},
};
use parking_lot::Mutex;
use std::{collections::VecDeque, io::Write, sync::Arc, time::Duration};

const HISTORY: usize = 1_000;
const HISTORY_HEADROOM: usize = 2 * HISTORY;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Size {
    cols: u16,
    rows: u16,
}
impl Dimensions for Size {
    fn columns(&self) -> usize {
        self.cols.into()
    }
    fn screen_lines(&self) -> usize {
        self.rows.into()
    }
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
}

#[derive(Clone, Default)]
struct Replies(Arc<Mutex<Vec<Event>>>);
impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(_) | Event::TextAreaSizeRequest(_) | Event::ColorRequest(..) => {
                self.0.lock().push(event);
            }
            // The Web document and clipboard do not belong to the PTY.
            _ => {}
        }
    }
}

// Each read is projected as a batch. A synchronized-output begin without a matching
// end must not freeze the PTY or defer a query until another read arrives.
#[derive(Default)]
struct ReadBatch;
impl Timeout for ReadBatch {
    fn set_timeout(&mut self, _: Duration) {}
    fn clear_timeout(&mut self) {}
    fn pending_timeout(&self) -> bool {
        false
    }
}

pub(super) struct Screen {
    term: Term<Replies>,
    parser: Processor<ReadBatch>,
    replies: Replies,
    size: Size,
    last: View,
    primary_size: Size,
    primary_history: VecDeque<PaintedRow>,
}

impl Screen {
    pub(super) fn new(cols: u16, rows: u16) -> Self {
        let size = Size { cols, rows };
        let replies = Replies::default();
        let term = Term::new(
            Config {
                scrolling_history: HISTORY_HEADROOM,
                osc52: Osc52::Disabled,
                ..Config::default()
            },
            &size,
            replies.clone(),
        );
        let last = View::new(&term, size);
        Self {
            term,
            parser: Processor::new(),
            replies,
            size,
            last,
            primary_size: size,
            primary_history: VecDeque::new(),
        }
    }

    pub(super) fn advance(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.parser.advance(&mut self.term, bytes);
        std::mem::take(&mut *self.replies.0.lock())
            .into_iter()
            .filter_map(|event| {
                let reply = match event {
                    Event::PtyWrite(text) => text,
                    Event::ColorRequest(index, reply) => {
                        reply(self.term.colors()[index].unwrap_or_else(|| default_color(index)))
                    }
                    Event::TextAreaSizeRequest(reply) => reply(WindowSize {
                        num_cols: self.size.cols,
                        num_lines: self.size.rows,
                        // PTY sizes are negotiated in character cells, not pixels.
                        cell_width: 0,
                        cell_height: 0,
                    }),
                    _ => return None,
                };
                Some(reply.into_bytes())
            })
            .collect()
    }

    pub(super) fn resize(&mut self, cols: u16, rows: u16) {
        self.size = Size { cols, rows };
        self.term.resize(self.size);
    }

    /// Reset and render at the authoritative size, independent of prior browser state.
    /// During the alternate screen, keep the last projected primary history under it.
    pub(super) fn snapshot(&self) -> Vec<u8> {
        let grid = self.term.grid();
        let mut output = b"\x1bc\x1b[?25l".to_vec();
        let mode = *self.term.mode();
        if mode.contains(TermMode::ALT_SCREEN) {
            if self.primary_size == self.size && !self.primary_history.is_empty() {
                let blank = PaintedRow::default();
                paint_lines(
                    &mut output,
                    self.primary_history
                        .iter()
                        .chain(std::iter::repeat_n(&blank, self.size.screen_lines())),
                );
            }
            output.extend_from_slice(b"\x1b[?1049h\x1b[H");
            paint_grid(&mut output, grid, 0, self.size.screen_lines());
        } else {
            paint_grid(
                &mut output,
                grid,
                -(grid.history_size().min(HISTORY) as i32),
                self.size.screen_lines(),
            );
        }
        paint_palette(&mut output, None, self.term.colors());
        paint_modes(&mut output, None, mode);
        paint_cursor(&mut output, &self.term);
        output
    }

    /// Project changes since the last update. Call after each read and resize,
    /// even with no subscribers, so a new subscription can start at this cut.
    pub(super) fn update(&mut self) -> Vec<u8> {
        let mode = *self.term.mode();
        let alt = mode.contains(TermMode::ALT_SCREEN);
        let switched = self.last.mode.contains(TermMode::ALT_SCREEN) != alt;
        let resized = self.size != self.last.size || (!alt && self.size != self.primary_size);
        let (added, cleared) = if alt {
            (0, false)
        } else {
            self.update_history(resized)
        };
        let output = if resized {
            self.snapshot()
        } else {
            self.patch(switched, alt, added, cleared)
        };
        self.last.update(&self.term, self.size);
        output
    }

    fn update_history(&mut self, resized: bool) -> (usize, bool) {
        let grid = self.term.grid();
        let count = grid.history_size();
        let old = self.primary_history.len();
        // While within the history headroom, the preceding tail must stay at its
        // old absolute index. A clear (ED 3 or RIS) can invalidate that prefix.
        let cleared = !resized
            && (count < old
                || (count < HISTORY_HEADROOM
                    && self.primary_history.back().is_some_and(|tail| {
                        *tail != PaintedRow::new(&grid[Line(old as i32 - count as i32 - 1)])
                    })));
        let added = if resized || cleared {
            self.primary_history.clear();
            count.min(HISTORY)
        } else {
            (count - old).min(HISTORY)
        };
        let evicted = (self.primary_history.len() + added).saturating_sub(HISTORY);
        self.primary_history.drain(..evicted);
        self.primary_history
            .extend((-(added as i32)..0).map(|line| PaintedRow::new(&grid[Line(line)])));
        self.primary_size = self.size;
        // Keep one additional history window of headroom between updates. Even
        // if a read fills all of it, its newest HISTORY rows replace old history.
        let grid = self.term.grid_mut();
        grid.update_history(HISTORY);
        grid.update_history(HISTORY_HEADROOM);
        (added, cleared)
    }

    fn patch(&self, switched: bool, alt: bool, added: usize, cleared: bool) -> Vec<u8> {
        let grid = self.term.grid();
        let mut output = Vec::new();
        if switched {
            output.extend_from_slice(if alt { b"\x1b[?1049h" } else { b"\x1b[?1049l" });
        }
        if cleared {
            output.extend_from_slice(b"\x1b[3J");
        }
        let rows = self.size.screen_lines();
        if switched || added != 0 || cleared {
            erase_rows(
                &mut output,
                0,
                rows,
                self.size.cols,
                !cleared && !switched && !alt,
            );
            let newly_scrolled = self
                .primary_history
                .iter()
                .skip(self.primary_history.len() - added);
            let viewport = (0..rows)
                .map(|line| PaintedRow::new(&grid[Line(line as i32)]))
                .collect::<Vec<_>>();
            paint_lines(&mut output, newly_scrolled.chain(&viewport));
        } else {
            self.paint_changes(&mut output, grid);
        }
        paint_palette(&mut output, Some(&self.last.colors), self.term.colors());
        paint_modes(&mut output, Some(self.last.mode), *self.term.mode());
        if !output.is_empty()
            || self.last.cursor != grid.cursor.point
            || self.last.cursor_style != self.term.cursor_style()
            || self.last.mode.contains(TermMode::SHOW_CURSOR)
                != self.term.mode().contains(TermMode::SHOW_CURSOR)
        {
            paint_cursor(&mut output, &self.term);
        }
        output
    }

    fn paint_changes(&self, output: &mut Vec<u8>, grid: &Grid<Cell>) {
        let rows = self.size.screen_lines();
        let last = self.last.rows.as_slice();
        let current = |row| &grid[Line(row as i32)];
        let wraps = |row: usize| wraps(current(row)) || wraps(&last[row]);
        let mut end = 0;
        while let Some(changed) = (end..rows).find(|&row| *current(row) != last[row]) {
            let mut start = changed;
            while start > end && wraps(start - 1) {
                start -= 1;
            }
            end = changed + 1;
            while end < rows && wraps(end - 1) {
                end += 1;
            }
            erase_rows(output, start, end, self.size.cols, true);
            paint_grid(output, grid, start as i32, end);
        }
    }
}

struct View {
    size: Size,
    mode: TermMode,
    rows: Vec<Row<Cell>>,
    cursor: Point,
    cursor_style: CursorStyle,
    colors: Colors,
}
impl View {
    fn new(term: &Term<Replies>, size: Size) -> Self {
        Self {
            size,
            mode: *term.mode(),
            rows: (0..size.screen_lines())
                .map(|line| term.grid()[Line(line as i32)].clone())
                .collect(),
            cursor: term.grid().cursor.point,
            cursor_style: term.cursor_style(),
            colors: *term.colors(),
        }
    }

    fn update(&mut self, term: &Term<Replies>, size: Size) {
        if self.size != size {
            *self = Self::new(term, size);
            return;
        }
        self.mode = *term.mode();
        self.cursor = term.grid().cursor.point;
        self.cursor_style = term.cursor_style();
        self.colors = *term.colors();
        for (line, row) in self.rows.iter_mut().enumerate() {
            let current = &term.grid()[Line(line as i32)];
            if row != current {
                row.clone_from(current);
            }
        }
    }
}

#[derive(Default, PartialEq, Eq)]
struct PaintedRow {
    bytes: Vec<u8>,
    wraps: bool,
}
impl PaintedRow {
    fn new(row: &Row<Cell>) -> Self {
        let wraps = wraps(row);
        let mut bytes = Vec::new();
        let mut style = Style::default();
        let len = row[..]
            .iter()
            .rposition(|cell| !cell.is_empty())
            .map_or(0, |i| i + 1);
        for cell in &row[..][..len] {
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let next = Style::from(cell);
            if next != style {
                next.paint(&mut bytes);
                style = next;
            }
            paint_char(&mut bytes, cell.c);
            if let Some(marks) = cell.zerowidth() {
                for &mark in marks {
                    paint_char(&mut bytes, mark);
                }
            }
        }
        Self { bytes, wraps }
    }
}

fn wraps(row: &Row<Cell>) -> bool {
    row[..]
        .last()
        .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE))
}

fn paint_char(output: &mut Vec<u8>, c: char) {
    // A stored tab represents the first cell of its expansion, not a tab command.
    let c = if c.is_control() { ' ' } else { c };
    output.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

fn paint_grid(output: &mut Vec<u8>, grid: &Grid<Cell>, start: i32, end: usize) {
    let lines = (start..end as i32)
        .map(|line| PaintedRow::new(&grid[Line(line)]))
        .collect::<Vec<_>>();
    paint_lines(output, &lines);
}

fn paint_lines<'a>(output: &mut Vec<u8>, lines: impl IntoIterator<Item = &'a PaintedRow>) {
    let mut previous_wraps = false;
    for (i, row) in lines.into_iter().enumerate() {
        if i > 0 {
            output.extend_from_slice(b"\x1b[0m");
            if !previous_wraps {
                output.extend_from_slice(b"\r\n");
            }
        }
        if row.bytes.is_empty() && previous_wraps {
            output.push(b' ');
        } else {
            output.extend_from_slice(&row.bytes);
        }
        previous_wraps = row.wraps;
    }
}

fn erase_rows(
    output: &mut Vec<u8>,
    start: usize,
    end: usize,
    cols: u16,
    preserve_first_wrap: bool,
) {
    output.extend_from_slice(b"\x1b[0m");
    for row in start..end {
        let _ = write!(output, "\x1b[{};1H", row + 1);
        // ECH preserves xterm's wrapped-line marker inherited from scrollback.
        if row == 0 && preserve_first_wrap {
            let _ = write!(output, "\x1b[{cols}X");
        } else {
            output.extend_from_slice(b"\x1b[2K");
        }
    }
    let _ = write!(output, "\x1b[{};1H", start + 1);
}

#[derive(PartialEq, Eq)]
struct Style {
    fg: Color,
    bg: Color,
    underline_color: Option<Color>,
    flags: Flags,
}
impl Default for Style {
    fn default() -> Self {
        Self::from(&Cell::default())
    }
}
impl From<&Cell> for Style {
    fn from(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            underline_color: cell.underline_color(),
            flags: cell.flags - (Flags::WRAPLINE | Flags::WIDE_CHAR),
        }
    }
}
impl Style {
    fn paint(&self, output: &mut Vec<u8>) {
        output.extend_from_slice(b"\x1b[0");
        for (flag, code) in [
            (Flags::BOLD, ";1"),
            (Flags::DIM, ";2"),
            (Flags::ITALIC, ";3"),
            (Flags::UNDERLINE, ";4"),
            (Flags::DOUBLE_UNDERLINE, ";4:2"),
            (Flags::UNDERCURL, ";4:3"),
            (Flags::DOTTED_UNDERLINE, ";4:4"),
            (Flags::DASHED_UNDERLINE, ";4:5"),
            (Flags::INVERSE, ";7"),
            (Flags::HIDDEN, ";8"),
            (Flags::STRIKEOUT, ";9"),
        ] {
            if self.flags.contains(flag) {
                output.extend_from_slice(code.as_bytes());
            }
        }
        paint_color(output, 38, self.fg);
        paint_color(output, 48, self.bg);
        if let Some(color) = self.underline_color {
            paint_color(output, 58, color);
        }
        output.push(b'm');
    }
}

fn paint_color(output: &mut Vec<u8>, selector: u8, color: Color) {
    match color {
        Color::Named(NamedColor::Foreground | NamedColor::Background) => {}
        Color::Named(color) if (color as u8) < 16 && (color as usize) < 16 && selector != 58 => {
            let index = color as u8;
            let base = if selector == 38 { 30 } else { 40 };
            let code = if index < 8 {
                base + index
            } else {
                base + 60 + index - 8
            };
            let _ = write!(output, ";{code}");
        }
        Color::Named(color) if (color as usize) < 16 => {
            let _ = write!(output, ";{selector};5;{}", color as u8);
        }
        Color::Named(_) => {}
        Color::Indexed(index) => {
            let _ = write!(output, ";{selector};5;{index}");
        }
        Color::Spec(Rgb { r, g, b }) => {
            let _ = write!(output, ";{selector};2;{r};{g};{b}");
        }
    }
}

fn paint_cursor(output: &mut Vec<u8>, term: &Term<Replies>) {
    let grid = term.grid();
    let Point { line, column } = grid.cursor.point;
    let _ = write!(output, "\x1b[{};{}H", line.0 + 1, column.0 + 1);
    let CursorStyle { shape, blinking } = term.cursor_style();
    let shape_code = match shape {
        CursorShape::Block | CursorShape::HollowBlock | CursorShape::Hidden => 2,
        CursorShape::Underline => 4,
        CursorShape::Beam => 6,
    } - u8::from(blinking);
    let _ = write!(output, "\x1b[{shape_code} q");
    let show = term.mode().contains(TermMode::SHOW_CURSOR) && shape != CursorShape::Hidden;
    output.extend_from_slice(if show { b"\x1b[?25h" } else { b"\x1b[?25l" });
}

fn paint_modes(output: &mut Vec<u8>, old: Option<TermMode>, new: TermMode) {
    let old = old.unwrap_or_default();
    // Reset any old mouse protocol before enabling a new one: xterm treats all
    // mouse modes as alternatives, even when unsetting an inactive mode.
    let removed = old - new;
    let added = new - old;
    for (modes, final_byte) in [(removed, 'l'), (added, 'h')] {
        for (flag, id) in [
            (TermMode::APP_CURSOR, 1),
            (TermMode::MOUSE_REPORT_CLICK, 1000),
            (TermMode::MOUSE_DRAG, 1002),
            (TermMode::MOUSE_MOTION, 1003),
            (TermMode::FOCUS_IN_OUT, 1004),
            (TermMode::SGR_MOUSE, 1006),
            (TermMode::BRACKETED_PASTE, 2004),
        ] {
            if modes.contains(flag) {
                let _ = write!(output, "\x1b[?{id}{final_byte}");
            }
        }
    }
    if (old ^ new).contains(TermMode::APP_KEYPAD) {
        output.extend_from_slice(if new.contains(TermMode::APP_KEYPAD) {
            b"\x1b="
        } else {
            b"\x1b>"
        });
    }
}

fn paint_palette(output: &mut Vec<u8>, old: Option<&Colors>, new: &Colors) {
    if old.is_none() {
        output.extend_from_slice(b"\x1b]104\x1b\\\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\");
    }
    for index in 0..=258 {
        let previous = old.and_then(|colors| colors[index]);
        match (previous, new[index]) {
            (a, b) if a == b => {}
            (_, Some(Rgb { r, g, b })) if index < 256 => {
                let _ = write!(output, "\x1b]4;{index};#{r:02x}{g:02x}{b:02x}\x1b\\");
            }
            (_, Some(Rgb { r, g, b })) => {
                let _ = write!(output, "\x1b]{};#{r:02x}{g:02x}{b:02x}\x1b\\", index - 246);
            }
            (_, None) if index < 256 => {
                let _ = write!(output, "\x1b]104;{index}\x1b\\");
            }
            (_, None) => {
                let _ = write!(output, "\x1b]{}\x1b\\", index - 146);
            }
        }
    }
}

fn default_color(index: usize) -> Rgb {
    let value = match index {
        0..=15 => [
            0x2e3436, 0xcc0000, 0x4e9a06, 0xc4a000, 0x3465a4, 0x75507b, 0x06989a, 0xd3d7cf,
            0x555753, 0xef2929, 0x8ae234, 0xfce94f, 0x729fcf, 0xad7fa8, 0x34e2e2, 0xeeeeec,
        ][index],
        16..=231 => {
            let steps = [0, 95, 135, 175, 215, 255];
            let index = index - 16;
            (steps[index / 36] << 16) | (steps[index / 6 % 6] << 8) | steps[index % 6]
        }
        232..=255 => ((index - 232) * 10 + 8) * 0x010101,
        257 => 0,
        _ => 0xffffff,
    };
    Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(screen: &Screen, line: i32) -> String {
        screen.term.grid()[Line(line)][..]
            .iter()
            .map(|cell| cell.c)
            .collect::<String>()
            .trim_end()
            .into()
    }

    #[test]
    fn answers_split_terminal_queries_without_projecting_them() {
        let mut screen = Screen::new(12, 4);
        assert!(screen.advance(b"hi\x1b[").is_empty());
        assert_eq!(
            screen.advance(b"6n\x1b[18t"),
            [b"\x1b[1;3R".to_vec(), b"\x1b[8;4;12t".to_vec()]
        );
        let mut browser = Screen::new(12, 4);
        assert!(browser.advance(&screen.snapshot()).is_empty());
        assert_eq!(text(&browser, 0), "hi");
    }

    #[test]
    fn does_not_project_titles_clipboard_or_osc_links() {
        let mut screen = Screen::new(40, 4);
        assert!(screen.advance(b"\x1b]2;evil title\x07\x1b]52;c;Zm9v\x07\x1b]52;c;?\x07\x1b]8;;javascript:alert(1)\x07text\x1b]8;;\x07").is_empty());
        let snapshot = screen.snapshot();
        let snapshot = std::str::from_utf8(&snapshot).unwrap();
        assert!(snapshot.contains("text"));
        assert!(!snapshot.contains("evil title"));
        assert!(!snapshot.contains("javascript"));
        assert!(!snapshot.contains("\x1b]52"));
    }

    #[test]
    fn snapshot_projects_wide_combining_wrapped_and_styled_cells() {
        let mut screen = Screen::new(6, 4);
        let bytes = "abcde\x1b[1;4:3;38;2;51;68;85;48;5;17;58;5;25m界e\u{301}\x1b[0m\x1b[?25l\x1b[6 q\x1b[?2004h".as_bytes();
        screen.advance(&bytes[..bytes.len() - 1]);
        screen.advance(&bytes[bytes.len() - 1..]);
        let mut browser = Screen::new(6, 4);
        assert!(browser.advance(&screen.snapshot()).is_empty());
        let actual = browser.term.grid();
        let expected = screen.term.grid();
        assert_eq!(text(&browser, 0), "abcde");
        for line in 1..4 {
            assert_eq!(
                actual[Line(line)],
                expected[Line(line)],
                "projected line {line}"
            );
        }
        assert!(wraps(&actual[Line(0)]));
        assert_eq!(actual.cursor.point, expected.cursor.point);
        assert_eq!(browser.term.mode(), screen.term.mode());
        assert_eq!(browser.term.cursor_style(), screen.term.cursor_style());
    }

    #[test]
    fn scroll_updates_append_history_and_do_not_reset_existing_view() {
        let mut screen = Screen::new(12, 2);
        screen.advance(b"line 1\r\nline 2\r\nline 3");
        screen.update();
        let mut browser = Screen::new(12, 2);
        browser.advance(&screen.snapshot());
        screen.advance(b"\r\nline 4");
        let update = screen.update();
        assert!(!update.windows(2).any(|window| window == b"\x1bc"));
        browser.advance(&update);
        assert_eq!(browser.term.grid().history_size(), 2);
        assert_eq!(text(&browser, -2), "line 1");
        assert_eq!(text(&browser, -1), "line 2");
        assert_eq!(text(&browser, 0), "line 3");
        assert_eq!(text(&browser, 1), "line 4");
        assert!(screen.update().is_empty());
    }

    #[test]
    fn reconnect_during_alternate_screen_keeps_primary_history_until_exit() {
        let mut screen = Screen::new(20, 2);
        screen.advance(b"old shell line\r\n$ vim\r\n");
        screen.update();
        screen.advance(b"\x1b[?1049h\x1b[Hvim editor");
        screen.update();
        let mut browser = Screen::new(20, 2);
        browser.advance(&screen.snapshot());
        assert!(browser.term.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(text(&browser, 0), "vim editor");
        assert_eq!(browser.term.grid().history_size(), 0);
        screen.advance(b"\x1b[?1049l$ next");
        browser.advance(&screen.update());
        assert!(!browser.term.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(text(&browser, -1), "old shell line");
        assert_eq!(text(&browser, 0), "$ vim");
        assert_eq!(text(&browser, 1), "$ next");
    }

    #[test]
    fn one_row_screen_scrollback_survives_an_alternate_screen_round_trip() {
        let mut screen = Screen::new(4, 1);
        screen.advance(b"one\r\ntwo");
        screen.update();
        screen.advance(b"\x1b[?1049h\x1b[Halt");
        screen.update();
        let mut browser = Screen::new(4, 1);
        browser.advance(&screen.snapshot());
        assert_eq!(text(&browser, 0), "alt");
        screen.advance(b"\x1b[?1049l\r\ntri");
        browser.advance(&screen.update());
        assert_eq!(
            (text(&browser, -2), text(&browser, -1), text(&browser, 0)),
            ("one".into(), "two".into(), "tri".into())
        );
    }

    #[test]
    fn scrollback_at_capacity_projects_only_new_rows() {
        let mut screen = Screen::new(12, 2);
        screen.advance(&b"old\r\n".repeat(HISTORY + 1));
        screen.update();
        let mut browser = Screen::new(12, 2);
        browser.advance(&screen.snapshot());
        assert_eq!(browser.term.grid().history_size(), HISTORY);
        screen.advance(b"latest\r\n\r\n");
        let update = screen.update();
        assert!(update.len() < 200);
        browser.advance(&update);
        assert_eq!(text(&browser, -1), "latest");
        assert_eq!(screen.term.grid().history_size(), HISTORY);
    }

    #[test]
    fn display_clear_discards_history_without_resetting_modes() {
        let mut screen = Screen::new(12, 2);
        screen.advance(b"old\r\nmid\r\nnew\x1b[?1h");
        screen.update();
        let mut browser = Screen::new(12, 2);
        browser.advance(&screen.snapshot());
        screen.advance(b"\x1b[3J");
        browser.advance(&screen.update());
        assert_eq!(browser.term.grid().history_size(), 0);
        assert_eq!(text(&browser, 0), "mid");
        assert!(browser.term.mode().contains(TermMode::APP_CURSOR));
    }
}
