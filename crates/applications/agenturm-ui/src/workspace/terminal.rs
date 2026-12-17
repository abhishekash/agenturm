//! Compact terminal output for the interactive cockpit.
//!
//! Ratatui computes a cell diff for every frame, but the default crossterm
//! backend serializes every cell through `queue!` and emits full foreground and
//! background colors whenever either changes. On a full-screen redraw such as
//! returning from a prompt reader to the roster that produces thousands of
//! temporary writes and redundant color escapes. This backend keeps the same
//! rendered cells while writing one compact byte buffer per frame:
//!
//! * unchanged blank cells whose only difference is an invisible foreground,
//!   bold, dim, italic or hidden attribute are skipped;
//! * spaces only change their effective background, never their foreground or
//!   font attributes;
//! * only the changed color channel and changed modifier bits are emitted;
//! * cursor moves use relative and newline shortcuts where those are shorter.
//!
//! The shadow grid records what was actually sent to the terminal, so skipped
//! cells stay visually accurate across frames, resizes and clears.

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use ratatui::style::{Color, Modifier};
use std::cell::Cell as Dimension;
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

pub(super) type CockpitTerminal = ratatui::Terminal<CompactBackend<io::Stdout>>;

const FRAME_CAPACITY: usize = 16 * 1024;
const BRIDGE_MAX: u16 = 4;
const SPACE_VISIBLE: Modifier = Modifier::UNDERLINED
    .union(Modifier::SLOW_BLINK)
    .union(Modifier::RAPID_BLINK)
    .union(Modifier::REVERSED)
    .union(Modifier::CROSSED_OUT);

/// Runs the workspace terminal with the compact backend while preserving the
/// same raw-mode, alternate-screen, panic-hook and restore lifecycle as
/// `ratatui::run`.
pub(super) fn run_cockpit_terminal<F, R>(f: F) -> io::Result<R>
where
    F: FnOnce(&mut CockpitTerminal) -> io::Result<R>,
{
    // Establish raw mode, the alternate screen and ratatui's panic hook.
    let _lifecycle = ratatui::try_init()?;
    let backend = CompactBackend::new(io::stdout());
    let mut terminal = match ratatui::Terminal::new(backend) {
        Ok(terminal) => terminal,
        Err(error) => {
            ratatui::restore();
            return Err(error);
        }
    };
    let result = f(&mut terminal);
    let flushed = terminal.backend_mut().flush();
    ratatui::restore();
    match (result, flushed) {
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        (Ok(value), Ok(())) => Ok(value),
    }
}

#[derive(Clone, Copy, Debug)]
struct VisualCell {
    blank: bool,
    fg: Color,
    bg: Color,
    modifier: Modifier,
}

impl Default for VisualCell {
    fn default() -> Self {
        Self {
            blank: true,
            fg: Color::Reset,
            bg: Color::Reset,
            modifier: Modifier::empty(),
        }
    }
}

impl VisualCell {
    fn from_cell(cell: &Cell) -> Self {
        Self {
            blank: is_blank(cell),
            fg: cell.fg,
            bg: cell.bg,
            modifier: cell.modifier,
        }
    }
}

fn is_blank(cell: &Cell) -> bool {
    let symbol = cell.symbol();
    symbol == " " || symbol.is_empty()
}

fn space_visible(modifier: Modifier) -> Modifier {
    modifier & SPACE_VISIBLE
}

/// Two cells are visually identical for terminal output when both are blank
/// and their effective background and visible-on-space attributes agree.
fn same_blank(previous: VisualCell, next: VisualCell) -> bool {
    if !previous.blank || !next.blank {
        return false;
    }
    let previous_visible = space_visible(previous.modifier);
    let next_visible = space_visible(next.modifier);
    if !previous_visible.is_empty() || !next_visible.is_empty() {
        return previous.fg == next.fg
            && previous.bg == next.bg
            && previous.modifier == next.modifier;
    }
    previous.bg == next.bg
}

pub(super) struct CompactBackend<W: Write> {
    writer: W,
    rows: Vec<Vec<VisualCell>>,
    frame: Vec<u8>,
    width: Dimension<u16>,
    height: Dimension<u16>,
    cursor_hidden: bool,
}

impl<W: Write> CompactBackend<W> {
    pub(super) fn new(writer: W) -> Self {
        Self {
            writer,
            rows: Vec::new(),
            frame: Vec::with_capacity(FRAME_CAPACITY),
            width: Dimension::new(0),
            height: Dimension::new(0),
            cursor_hidden: false,
        }
    }

    #[cfg(test)]
    fn writer(&self) -> &W {
        &self.writer
    }

    #[cfg(test)]
    fn into_writer(self) -> W {
        self.writer
    }

    fn clear_shadow(&mut self) {
        self.rows.clear();
    }
}

fn bridgeable(
    rows: &[Vec<VisualCell>],
    y: u16,
    from: u16,
    to: u16,
    bg: Color,
    modifier: Modifier,
) -> bool {
    if from >= to || to - from > BRIDGE_MAX || !space_visible(modifier).is_empty() {
        return false;
    }
    (from..to).all(|x| {
        rows.get(usize::from(y))
            .and_then(|row| row.get(usize::from(x)))
            .is_some_and(|cell| {
                cell.blank && space_visible(cell.modifier).is_empty() && cell.bg == bg
            })
    })
}

struct Pending<'a> {
    x: u16,
    y: u16,
    cell: &'a Cell,
    space: bool,
}

fn paint(
    pending: &[Pending<'_>],
    order: &[usize],
    rows: &mut Vec<Vec<VisualCell>>,
    frame: &mut Vec<u8>,
) {
    let mut ansi = Ansi {
        frame,
        fg: Color::Reset,
        bg: Color::Reset,
        modifier: Modifier::empty(),
    };
    let mut cursor: Option<(u16, u16)> = None;
    for &index in order {
        let item = &pending[index];
        let (x, y, cell) = (item.x, item.y, item.cell);
        if cursor != Some((x, y)) {
            let mut moved = false;
            if let Some((cx, cy)) = cursor {
                if cy == y && cx < x {
                    let gap = x - cx;
                    if bridgeable(rows, y, cx, x, ansi.bg, ansi.modifier) {
                        for column in cx..x {
                            ansi.frame.push(b' ');
                            let bridged = VisualCell {
                                blank: true,
                                fg: ansi.fg,
                                bg: ansi.bg,
                                modifier: ansi.modifier,
                            };
                            set_visual(rows, column, y, bridged);
                        }
                        moved = true;
                    } else {
                        ansi.frame.extend_from_slice(b"\x1b[");
                        push_number(ansi.frame, gap);
                        ansi.frame.push(b'C');
                        moved = true;
                    }
                } else if cy < y && cy + 1 == y {
                    ansi.frame.extend_from_slice(b"\r\n");
                    if x > 0 {
                        if bridgeable(rows, y, 0, x, ansi.bg, ansi.modifier) {
                            for column in 0..x {
                                ansi.frame.push(b' ');
                                let bridged = VisualCell {
                                    blank: true,
                                    fg: ansi.fg,
                                    bg: ansi.bg,
                                    modifier: ansi.modifier,
                                };
                                set_visual(rows, column, y, bridged);
                            }
                        } else {
                            ansi.frame.extend_from_slice(b"\x1b[");
                            push_number(ansi.frame, x + 1);
                            ansi.frame.push(b'G');
                        }
                    }
                    moved = true;
                }
            }
            if !moved {
                ansi.frame.extend_from_slice(b"\x1b[");
                push_number(ansi.frame, y + 1);
                ansi.frame.push(b';');
                push_number(ansi.frame, x + 1);
                ansi.frame.push(b'H');
            }
        }
        if item.space {
            ansi.space(cell.bg);
        } else {
            ansi.style(cell);
        }
        let symbol = cell.symbol();
        ansi.frame.extend_from_slice(symbol.as_bytes());
        let width = u16::try_from(UnicodeWidthStr::width(symbol))
            .unwrap_or(u16::MAX)
            .max(1);
        let mut characters = symbol.chars();
        let single_width_one =
            characters.next().is_some() && characters.next().is_none() && width == 1;
        // Wide or multi-codepoint symbols do not leave the cursor at x + 1
        // on every terminal/parser. Force an explicit position before the
        // next cell instead of relying on implicit cursor advance.
        cursor = if single_width_one {
            Some((x.saturating_add(1), y))
        } else {
            None
        };
        let stored = VisualCell {
            blank: item.space || is_blank(cell),
            fg: ansi.fg,
            bg: ansi.bg,
            modifier: ansi.modifier,
        };
        set_visual(rows, x, y, stored);
        // Wide glyphs also own their continuation cells, which the buffer
        // diff skips. Mark them non-blank so replacement repaints them.
        for extra in 1..width {
            let Some(column) = x.checked_add(extra) else {
                break;
            };
            set_visual(
                rows,
                column,
                y,
                VisualCell {
                    blank: false,
                    ..stored
                },
            );
        }
    }
    ansi.reset();
}

fn push_number(out: &mut Vec<u8>, mut value: u16) {
    if value == 0 {
        out.push(b'0');
        return;
    }
    let mut digits = [0u8; 5];
    let mut length = 0;
    while value > 0 {
        digits[length] = b'0' + (value % 10) as u8;
        value /= 10;
        length += 1;
    }
    while length > 0 {
        length -= 1;
        out.push(digits[length]);
    }
}

fn push_separator(out: &mut Vec<u8>) {
    if !out.is_empty() {
        out.push(b';');
    }
}

fn push_color(out: &mut Vec<u8>, color: Color, background: bool) {
    push_separator(out);
    let base = if background { 40 } else { 30 };
    let bright = if background { 100 } else { 90 };
    match color {
        Color::Reset => push_number(out, if background { 49 } else { 39 }),
        Color::Black => push_number(out, base),
        Color::Red => push_number(out, base + 1),
        Color::Green => push_number(out, base + 2),
        Color::Yellow => push_number(out, base + 3),
        Color::Blue => push_number(out, base + 4),
        Color::Magenta => push_number(out, base + 5),
        Color::Cyan => push_number(out, base + 6),
        Color::Gray => push_number(out, base + 7),
        Color::DarkGray => push_number(out, bright),
        Color::LightRed => push_number(out, bright + 1),
        Color::LightGreen => push_number(out, bright + 2),
        Color::LightYellow => push_number(out, bright + 3),
        Color::LightBlue => push_number(out, bright + 4),
        Color::LightMagenta => push_number(out, bright + 5),
        Color::LightCyan => push_number(out, bright + 6),
        Color::White => push_number(out, bright + 7),
        Color::Indexed(index) => {
            push_number(out, if background { 48 } else { 38 });
            out.extend_from_slice(b";5;");
            push_number(out, u16::from(index));
        }
        Color::Rgb(r, g, b) => {
            push_number(out, if background { 48 } else { 38 });
            out.extend_from_slice(b";2;");
            push_number(out, u16::from(r));
            out.push(b';');
            push_number(out, u16::from(g));
            out.push(b';');
            push_number(out, u16::from(b));
        }
    }
}

struct Ansi<'a> {
    frame: &'a mut Vec<u8>,
    fg: Color,
    bg: Color,
    modifier: Modifier,
}

impl Ansi<'_> {
    fn push_modifier(&self, params: &mut Vec<u8>, code: u16) {
        push_separator(params);
        push_number(params, code);
    }

    fn style(&mut self, cell: &Cell) {
        let removed = self.modifier & !cell.modifier;
        let added = cell.modifier & !self.modifier;
        let mut params = Vec::new();
        let reset_bold_dim = removed.intersects(Modifier::BOLD | Modifier::DIM);
        if reset_bold_dim {
            self.push_modifier(&mut params, 22);
            if cell.modifier.contains(Modifier::BOLD)
                && (added.contains(Modifier::BOLD) || self.modifier.contains(Modifier::BOLD))
            {
                self.push_modifier(&mut params, 1);
            }
            if cell.modifier.contains(Modifier::DIM)
                && (added.contains(Modifier::DIM) || self.modifier.contains(Modifier::DIM))
            {
                self.push_modifier(&mut params, 2);
            }
        } else {
            if added.contains(Modifier::BOLD) {
                self.push_modifier(&mut params, 1);
            }
            if added.contains(Modifier::DIM) {
                self.push_modifier(&mut params, 2);
            }
        }
        if removed.contains(Modifier::ITALIC) {
            self.push_modifier(&mut params, 23);
        }
        if added.contains(Modifier::ITALIC) {
            self.push_modifier(&mut params, 3);
        }
        if removed.contains(Modifier::UNDERLINED) {
            self.push_modifier(&mut params, 24);
        }
        if added.contains(Modifier::UNDERLINED) {
            self.push_modifier(&mut params, 4);
        }
        let reset_blink = removed.intersects(Modifier::SLOW_BLINK | Modifier::RAPID_BLINK);
        if reset_blink {
            self.push_modifier(&mut params, 25);
            if cell.modifier.contains(Modifier::SLOW_BLINK) {
                self.push_modifier(&mut params, 5);
            }
            if cell.modifier.contains(Modifier::RAPID_BLINK) {
                self.push_modifier(&mut params, 6);
            }
        } else {
            if added.contains(Modifier::SLOW_BLINK) {
                self.push_modifier(&mut params, 5);
            }
            if added.contains(Modifier::RAPID_BLINK) {
                self.push_modifier(&mut params, 6);
            }
        }
        if removed.contains(Modifier::REVERSED) {
            self.push_modifier(&mut params, 27);
        }
        if added.contains(Modifier::REVERSED) {
            self.push_modifier(&mut params, 7);
        }
        if removed.contains(Modifier::HIDDEN) {
            self.push_modifier(&mut params, 28);
        }
        if added.contains(Modifier::HIDDEN) {
            self.push_modifier(&mut params, 8);
        }
        if removed.contains(Modifier::CROSSED_OUT) {
            self.push_modifier(&mut params, 29);
        }
        if added.contains(Modifier::CROSSED_OUT) {
            self.push_modifier(&mut params, 9);
        }
        if self.fg != cell.fg {
            push_color(&mut params, cell.fg, false);
        }
        if self.bg != cell.bg {
            push_color(&mut params, cell.bg, true);
        }
        if !params.is_empty() {
            self.frame.extend_from_slice(b"\x1b[");
            self.frame.extend_from_slice(&params);
            self.frame.push(b'm');
            self.fg = cell.fg;
            self.bg = cell.bg;
            self.modifier = cell.modifier;
        }
    }

    /// Emits the visible attributes of a blank space cell. Foreground and
    /// glyph modifiers cannot be seen on a space, but underline, blink,
    /// reverse and strikethrough can, so those are cleared when present.
    fn space(&mut self, background: Color) {
        let visible = space_visible(self.modifier);
        if visible.is_empty() && self.bg == background {
            return;
        }
        let mut params = Vec::new();
        if visible.contains(Modifier::UNDERLINED) {
            self.push_modifier(&mut params, 24);
        }
        if visible.intersects(Modifier::SLOW_BLINK | Modifier::RAPID_BLINK) {
            self.push_modifier(&mut params, 25);
        }
        if visible.contains(Modifier::REVERSED) {
            self.push_modifier(&mut params, 27);
        }
        if visible.contains(Modifier::CROSSED_OUT) {
            self.push_modifier(&mut params, 29);
        }
        if self.bg != background {
            push_color(&mut params, background, true);
        }
        self.frame.extend_from_slice(b"\x1b[");
        self.frame.extend_from_slice(&params);
        self.frame.push(b'm');
        self.modifier &= !SPACE_VISIBLE;
        self.bg = background;
    }

    fn reset(&mut self) {
        self.frame.extend_from_slice(b"\x1b[39m\x1b[49m\x1b[0m");
    }
}

impl<W: Write> Backend for CompactBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.frame.clear();
        let mut pending: Vec<Pending<'a>> = Vec::new();
        {
            let rows = &self.rows;
            for (x, y, cell) in content {
                let previous = rows
                    .get(usize::from(y))
                    .and_then(|row| row.get(usize::from(x)))
                    .copied()
                    .unwrap_or_default();
                let target = VisualCell::from_cell(cell);
                if same_blank(previous, target) {
                    continue;
                }
                let space = is_blank(cell) && space_visible(cell.modifier).is_empty();
                pending.push(Pending { x, y, cell, space });
            }
        }
        let max_column = pending
            .iter()
            .map(|item| item.x.saturating_add(1))
            .max()
            .unwrap_or(0);
        let max_row = pending
            .iter()
            .map(|item| item.y.saturating_add(1))
            .max()
            .unwrap_or(0);
        let width = self.width.get().max(max_column);
        let height = self.height.get().max(max_row);
        let full_frame = pending.len().saturating_mul(2)
            > usize::from(width).saturating_mul(usize::from(height));
        let mut order: Vec<usize> = (0..pending.len()).collect();
        if full_frame {
            // Large full-screen repaints stay bottom-up so a fresh roster's
            // selected row and summary are written in the final PTY chunk
            // while readers drain the frame.
            order.sort_by_key(|&index| (std::cmp::Reverse(pending[index].y), pending[index].x));
        } else {
            // Compact frames paint rows closest to the top or bottom edge
            // first so header, footer and status rows update promptly on both
            // prompt opens and returns, while each row keeps its cells in
            // left-to-right order (keeping text runs contiguous in the output
            // stream for terminal readers and tests).
            order.sort_by_key(|&index| {
                let y = pending[index].y;
                let edge_distance = y.min(height.saturating_sub(1).saturating_sub(y));
                (edge_distance, y, pending[index].x)
            });
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/tmp/d035-frame-debug.log")
        {
            use std::io::Write as _;
            let _ = writeln!(
                f,
                "DEBUG draw pending={} width={} height={} full={} order0={:?}",
                pending.len(),
                width,
                height,
                full_frame,
                order.first().map(|&i| (pending[i].x, pending[i].y))
            );
        }
        let Self {
            rows,
            frame,
            writer: _,
            width: _,
            height: _,
            cursor_hidden: _,
        } = self;
        paint(&pending, &order, rows, frame);
        let frame = std::mem::take(frame);
        let len = frame.len();
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/tmp/d035-frame-debug.log")
        {
            use std::io::Write as _;
            let _ = writeln!(f, "DEBUG write_start len={len}");
        }
        let result = self.writer.write_all(&frame);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/tmp/d035-frame-debug.log")
        {
            use std::io::Write as _;
            let _ = writeln!(f, "DEBUG write_done len={len} ok={}", result.is_ok());
        }
        self.frame = frame;
        result
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        let mut backend = CrosstermBackend::new(&mut self.writer);
        backend.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        let skipped = self.cursor_hidden;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/tmp/d035-frame-debug.log")
        {
            use std::io::Write as _;
            let _ = writeln!(f, "DEBUG hide skipped={skipped}");
        }
        if self.cursor_hidden {
            return Ok(());
        }
        self.cursor_hidden = true;
        let result = self.writer.write_all(b"\x1b[?25l");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/tmp/d035-frame-debug.log")
        {
            use std::io::Write as _;
            let _ = writeln!(f, "DEBUG hide_done ok={}", result.is_ok());
        }
        result
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.cursor_hidden = false;
        self.writer.write_all(b"\x1b[?25h")
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        let mut backend = CrosstermBackend::new(&mut self.writer);
        backend.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let Position { x, y } = position.into();
        let mut sequence = Vec::with_capacity(16);
        sequence.extend_from_slice(b"\x1b[");
        push_number(&mut sequence, y + 1);
        sequence.push(b';');
        push_number(&mut sequence, x + 1);
        sequence.push(b'H');
        self.writer.write_all(&sequence)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.clear_shadow();
        self.writer.write_all(b"\x1b[2J")?;
        self.writer.flush()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        let sequence: &[u8] = match clear_type {
            ClearType::All => b"\x1b[2J",
            ClearType::AfterCursor => b"\x1b[0J",
            ClearType::BeforeCursor => b"\x1b[1J",
            ClearType::CurrentLine => b"\x1b[2K",
            ClearType::UntilNewLine => b"\x1b[0K",
        };
        self.clear_shadow();
        self.writer.write_all(sequence)?;
        self.writer.flush()
    }

    fn size(&self) -> io::Result<Size> {
        let (width, height) = ratatui::crossterm::terminal::size()?;
        self.width.set(width);
        self.height.set(height);
        Ok(Size { width, height })
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        let mut backend = CrosstermBackend::new(&mut self.writer);
        let size = backend.window_size()?;
        self.width.set(size.columns_rows.width);
        self.height.set(size.columns_rows.height);
        Ok(size)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/tmp/d035-frame-debug.log")
        {
            use std::io::Write as _;
            let _ = writeln!(f, "DEBUG flush_start");
        }
        let result = self.writer.flush();
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/tmp/d035-frame-debug.log")
        {
            use std::io::Write as _;
            let _ = writeln!(f, "DEBUG flush_done ok={}", result.is_ok());
        }
        result
    }
}

fn set_visual(rows: &mut Vec<Vec<VisualCell>>, x: u16, y: u16, cell: VisualCell) {
    let y = usize::from(y);
    if rows.len() <= y {
        rows.resize_with(y + 1, Vec::new);
    }
    let x = usize::from(x);
    let row = &mut rows[y];
    if row.len() <= x {
        row.resize(x + 1, VisualCell::default());
    }
    row[x] = cell;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(symbol: &str, fg: Color, bg: Color, modifier: Modifier) -> Cell {
        let mut cell = Cell::default();
        cell.set_symbol(symbol);
        cell.fg = fg;
        cell.bg = bg;
        cell.modifier = modifier;
        cell
    }

    fn draw<W: Write>(backend: &mut CompactBackend<W>, cells: &[(u16, u16, Cell)]) {
        backend
            .draw(
                cells
                    .iter()
                    .map(|(x, y, cell)| (*x, *y, cell))
                    .collect::<Vec<_>>()
                    .into_iter(),
            )
            .unwrap();
        backend.flush().unwrap();
    }

    #[test]
    fn invisible_blank_style_changes_are_not_emitted() {
        let mut backend = CompactBackend::new(Vec::new());
        let first = cell(
            " ",
            Color::Rgb(200, 200, 200),
            Color::Rgb(20, 30, 20),
            Modifier::BOLD,
        );
        draw(&mut backend, &[(0, 0, first)]);
        let after_first = backend.writer().len();
        assert!(after_first > 0);
        let second = cell(
            " ",
            Color::Rgb(100, 100, 100),
            Color::Rgb(20, 30, 20),
            Modifier::empty(),
        );
        draw(&mut backend, &[(0, 0, second)]);
        // Only the trailing reset is written: the blank cell itself is unchanged.
        assert_eq!(
            backend.writer().len(),
            after_first + b"\x1b[39m\x1b[49m\x1b[0m".len()
        );
    }

    #[test]
    fn blank_background_changes_are_still_emitted() {
        let mut backend = CompactBackend::new(Vec::new());
        draw(
            &mut backend,
            &[(
                0,
                0,
                cell(
                    " ",
                    Color::Rgb(200, 200, 200),
                    Color::Rgb(20, 30, 20),
                    Modifier::empty(),
                ),
            )],
        );
        let after_first = backend.writer().len();
        draw(
            &mut backend,
            &[(
                0,
                0,
                cell(
                    " ",
                    Color::Rgb(200, 200, 200),
                    Color::Rgb(30, 40, 30),
                    Modifier::empty(),
                ),
            )],
        );
        assert!(backend.writer().len() > after_first);
    }

    #[test]
    fn foreground_only_changes_do_not_repeat_the_unchanged_background() {
        let mut backend = CompactBackend::new(Vec::new());
        let bg = Color::Rgb(28, 34, 30);
        draw(
            &mut backend,
            &[
                (
                    0,
                    0,
                    cell("a", Color::Rgb(237, 241, 231), bg, Modifier::empty()),
                ),
                (
                    1,
                    0,
                    cell("b", Color::Rgb(171, 180, 165), bg, Modifier::empty()),
                ),
            ],
        );
        let bytes = backend.into_writer();
        let background = b"48;2;28;34;30";
        assert_eq!(
            bytes
                .windows(background.len())
                .filter(|window| *window == background)
                .count(),
            1,
            "unchanged background should be emitted once: {:?}",
            String::from_utf8_lossy(&bytes)
        );
    }

    #[test]
    fn clear_forces_the_same_content_to_be_redrawn() {
        let mut backend = CompactBackend::new(Vec::new());
        let content = [(
            0,
            0,
            cell("x", Color::Reset, Color::Reset, Modifier::empty()),
        )];
        draw(&mut backend, &content);
        let after_first = backend.writer().len();
        backend.clear().unwrap();
        let after_clear = backend.writer().len();
        draw(&mut backend, &content);
        assert!(backend.writer().len() > after_clear);
        assert!(after_clear > after_first);
    }

    #[test]
    fn small_blank_gaps_advance_with_spaces_and_update_the_shadow() {
        let mut backend = CompactBackend::<Vec<u8>>::new(Vec::new());
        let bg = Color::Rgb(28, 34, 30);
        let fg = Color::Rgb(237, 241, 231);
        draw(
            &mut backend,
            &[
                (0, 0, cell("a", fg, bg, Modifier::empty())),
                (1, 0, cell(" ", fg, bg, Modifier::empty())),
                (2, 0, cell("a", fg, bg, Modifier::empty())),
            ],
        );
        let before = backend.writer().len();
        draw(
            &mut backend,
            &[
                (0, 0, cell("x", fg, bg, Modifier::empty())),
                (2, 0, cell("y", fg, bg, Modifier::empty())),
            ],
        );
        let output = &backend.writer()[before..];
        let text = String::from_utf8_lossy(output);
        assert!(text.contains("x y"), "{text:?}");
        assert!(!text.contains("\x1b[1C"), "{text:?}");
        assert!(!text.contains("\x1b[1;3H"), "{text:?}");
    }
    #[test]
    fn repeated_hide_cursor_is_not_reemitted_until_shown() {
        let mut backend = CompactBackend::<Vec<u8>>::new(Vec::new());
        backend.hide_cursor().unwrap();
        backend.hide_cursor().unwrap();
        let count = |bytes: &[u8], needle: &[u8]| {
            bytes
                .windows(needle.len())
                .filter(|window| *window == needle)
                .count()
        };
        assert_eq!(count(backend.writer(), b"\x1b[?25l"), 1);
        backend.show_cursor().unwrap();
        backend.hide_cursor().unwrap();
        assert_eq!(count(backend.writer(), b"\x1b[?25l"), 2);
        assert_eq!(count(backend.writer(), b"\x1b[?25h"), 1);
    }

    #[test]
    fn edge_rows_are_painted_before_middle_rows() {
        let mut backend = CompactBackend::<Vec<u8>>::new(Vec::new());
        backend.width.set(120);
        backend.height.set(6);
        let style = Color::Reset;
        draw(
            &mut backend,
            &[
                (0, 0, cell("a", style, style, Modifier::empty())),
                (0, 1, cell("b", style, style, Modifier::empty())),
                (0, 4, cell("c", style, style, Modifier::empty())),
                (0, 5, cell("d", style, style, Modifier::empty())),
            ],
        );
        let bytes = backend.into_writer();
        let index = |needle: &[u8]| {
            bytes
                .windows(needle.len())
                .position(|window| window == needle)
                .unwrap()
        };
        let a = index(b"a");
        let b = index(b"b");
        let c = index(b"c");
        let d = index(b"d");
        assert!(
            a < d && d < b && b < c,
            "{:?}",
            String::from_utf8_lossy(&bytes)
        );
    }

    #[test]
    fn blank_space_keeps_invisible_foreground_and_bold_out_of_the_stream() {
        let mut backend = CompactBackend::<Vec<u8>>::new(Vec::new());
        let fg = Color::Rgb(237, 241, 231);
        let bg = Color::Rgb(28, 34, 30);
        draw(&mut backend, &[(0, 0, cell("a", fg, bg, Modifier::BOLD))]);
        let before = backend.writer().len();
        draw(
            &mut backend,
            &[(
                1,
                0,
                cell(" ", Color::Rgb(171, 180, 165), bg, Modifier::empty()),
            )],
        );
        let output = &backend.writer()[before..];
        let text = String::from_utf8_lossy(output);
        assert!(text.contains(" \x1b[39m"), "{text:?}");
        assert!(!text.contains("38;2"), "{text:?}");
        assert!(!text.contains("22m"), "{text:?}");
    }

    #[test]
    fn wide_glyph_continuation_cells_are_repainted_when_replaced() {
        let mut backend = CompactBackend::<Vec<u8>>::new(Vec::new());
        draw(
            &mut backend,
            &[(
                0,
                0,
                cell("界", Color::Reset, Color::Reset, Modifier::empty()),
            )],
        );
        let before = backend.writer().len();
        draw(
            &mut backend,
            &[(
                1,
                0,
                cell(" ", Color::Reset, Color::Reset, Modifier::empty()),
            )],
        );
        let output = &backend.writer()[before..];
        let text = String::from_utf8_lossy(output);
        assert!(text.contains(' '), "{text:?}");
    }

    #[test]
    fn wide_glyph_uses_explicit_position_before_the_following_cell() {
        let mut backend = CompactBackend::<Vec<u8>>::new(Vec::new());
        draw(
            &mut backend,
            &[
                (
                    0,
                    0,
                    cell("支", Color::Rgb(1, 2, 3), Color::Reset, Modifier::empty()),
                ),
                (
                    2,
                    0,
                    cell("x", Color::Rgb(1, 2, 3), Color::Reset, Modifier::empty()),
                ),
            ],
        );
        let bytes = backend.into_writer();
        let wide = "支".as_bytes();
        let position = bytes
            .windows(wide.len())
            .position(|window| window == wide)
            .expect("wide glyph emitted");
        let after_wide = &bytes[position + wide.len()..];
        assert!(
            after_wide.starts_with(b"\x1b[1;3Hx"),
            "{:?}",
            String::from_utf8_lossy(after_wide)
        );
    }
}
