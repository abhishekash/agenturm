//! Persistent, scrollable contextual keyboard reference.
//!
//! The shell opens one overlay from the shared action inventory. Opening help
//! never mutates the underlying view, so drafts, selections and scroll survive
//! `F1` and return to the exact same control.

use crate::{heading_style, surface, theme, visible_text};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HelpOutcome {
    /// Help is not open, so the key belongs to the enclosing view.
    Ignored,
    Consumed,
    Close,
    Quit,
}

/// Keep wrap whitespace in the chunks so reflow can still locate a byte
/// offset in the original display line. The renderer hides trailing gaps.
fn word_chunks(text: &str, width: usize) -> Vec<String> {
    let text = visible_text(text);
    if text.is_empty() {
        return vec![text];
    }

    let mut remaining = text.as_str();
    let mut chunks = Vec::new();
    while !remaining.is_empty() {
        let mut offset = 0;
        let mut cells = 0;
        let mut word_break = None;
        let mut has_word = false;
        for grapheme in Span::raw(remaining).styled_graphemes(Style::default()) {
            let end = offset + grapheme.symbol.len();
            let whitespace = grapheme.symbol.chars().all(char::is_whitespace);
            if whitespace && has_word {
                word_break = Some(end);
            }
            let grapheme_cells = UnicodeWidthStr::width(grapheme.symbol);
            if cells + grapheme_cells > width {
                // A long token can wrap at a grapheme boundary. Always
                // consume the first grapheme, even before the initial draw.
                offset = word_break.unwrap_or(if offset == 0 { end } else { offset });
                break;
            }
            has_word |= !whitespace;
            cells += grapheme_cells;
            offset = end;
        }
        let (chunk, rest) = remaining.split_at(offset);
        chunks.push(chunk.to_owned());
        remaining = rest;
    }
    chunks
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HelpLine {
    pub(crate) text: String,
    pub(crate) heading: bool,
}

#[derive(Default)]
pub(crate) struct Help {
    open: bool,
    title: String,
    lines: Vec<HelpLine>,
    scroll: usize,
    viewport_height: usize,
    viewport_width: usize,
    query: String,
    search_editing: bool,
}

impl Help {
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    #[allow(dead_code)]
    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    #[allow(dead_code)]
    pub(crate) fn scroll(&self) -> usize {
        self.scroll
    }

    #[allow(dead_code)]
    pub(crate) fn lines(&self) -> &[HelpLine] {
        &self.lines
    }

    #[allow(dead_code)]
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    #[allow(dead_code)]
    pub(crate) fn is_searching(&self) -> bool {
        self.search_editing || !self.query.is_empty()
    }

    pub(crate) fn open(
        &mut self,
        title: impl Into<String>,
        sections: Vec<(&'static str, Vec<String>)>,
    ) {
        self.open = true;
        self.title = title.into();
        self.scroll = 0;
        self.query.clear();
        self.search_editing = false;
        self.lines.clear();
        for (heading, entries) in sections {
            if !self.lines.is_empty() {
                self.lines.push(HelpLine {
                    text: String::new(),
                    heading: false,
                });
            }
            self.lines.push(HelpLine {
                text: heading.to_owned(),
                heading: true,
            });
            self.lines.extend(entries.into_iter().map(|text| HelpLine {
                text,
                heading: false,
            }));
        }
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.scroll = 0;
        self.query.clear();
        self.search_editing = false;
    }

    /// Applies one key while help is open. Escape/F1/? close, q requests quit,
    /// and `/` opens the help search input. While search is editing, printable
    /// keys (including q and ?) stay literal search text.
    pub(crate) fn key(&mut self, key: KeyEvent) -> HelpOutcome {
        if !self.open {
            return HelpOutcome::Ignored;
        }
        let code = crate::keymap::plain(key).unwrap_or(KeyCode::Null);
        if self.search_editing {
            match code {
                KeyCode::Esc | KeyCode::F(1) => {
                    self.close();
                    return HelpOutcome::Close;
                }
                KeyCode::Enter => {
                    self.search_editing = false;
                    self.clamp();
                    return HelpOutcome::Consumed;
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.scroll = 0;
                    self.clamp();
                    return HelpOutcome::Consumed;
                }
                _ => {}
            }
            if key.modifiers == crossterm::event::KeyModifiers::CONTROL
                && matches!(key.code, KeyCode::Char('a' | 'A' | 'u' | 'U'))
            {
                self.query.clear();
                self.scroll = 0;
                self.clamp();
                return HelpOutcome::Consumed;
            }
            if let Some(character) = crate::keymap::text_key(key) {
                if self.query.len() + character.len_utf8() <= 128 {
                    self.query.push(character);
                    self.scroll = 0;
                    self.clamp();
                }
                return HelpOutcome::Consumed;
            }
            self.scroll_key(code);
            self.clamp();
            return HelpOutcome::Consumed;
        }
        match code {
            KeyCode::Esc | KeyCode::F(1) | KeyCode::Char('?') => {
                self.close();
                return HelpOutcome::Close;
            }
            KeyCode::Char('q') => return HelpOutcome::Quit,
            KeyCode::Char('/') => {
                self.search_editing = true;
                self.scroll = 0;
            }
            _ => self.scroll_key(code),
        }
        self.clamp();
        HelpOutcome::Consumed
    }

    fn scroll_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(self.page()),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(self.page()),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = self.wrapped_len(),
            _ => {}
        }
    }

    fn page(&self) -> usize {
        self.viewport_height.max(1)
    }

    fn chunks(&self, line: &HelpLine) -> Vec<String> {
        word_chunks(&line.text, self.viewport_width.max(1))
    }

    fn line_matches(line: &HelpLine, words: &[String]) -> bool {
        let text = line.text.to_lowercase();
        words.iter().all(|word| text.contains(word))
    }

    /// The visible lines after applying the compact search filter. Headings are
    /// retained only with matching entries; the canonical wrapped ordering is
    /// unchanged so scroll anchors keep working during resize.
    fn displayed_lines(&self) -> Vec<HelpLine> {
        let query = self.query.trim().to_lowercase();
        if query.is_empty() {
            return self.lines.clone();
        }
        let words = query
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut output = Vec::new();
        let mut index = 0;
        while index < self.lines.len() {
            let line = &self.lines[index];
            if !line.heading {
                if !line.text.is_empty() && Self::line_matches(line, &words) {
                    if !output.is_empty() {
                        output.push(HelpLine {
                            text: String::new(),
                            heading: false,
                        });
                    }
                    output.push(line.clone());
                }
                index += 1;
                continue;
            }
            let mut end = index + 1;
            while end < self.lines.len()
                && !self.lines[end].heading
                && !self.lines[end].text.is_empty()
            {
                end += 1;
            }
            let heading_matches = Self::line_matches(line, &words);
            let entries = if heading_matches {
                self.lines[index + 1..end].to_vec()
            } else {
                self.lines[index + 1..end]
                    .iter()
                    .filter(|entry| Self::line_matches(entry, &words))
                    .cloned()
                    .collect::<Vec<_>>()
            };
            if heading_matches || !entries.is_empty() {
                if !output.is_empty() {
                    output.push(HelpLine {
                        text: String::new(),
                        heading: false,
                    });
                }
                output.push(line.clone());
                output.extend(entries);
            }
            index = end;
        }
        output
    }

    fn wrapped_len(&self) -> usize {
        self.displayed_lines()
            .iter()
            .map(|line| self.chunks(line).len())
            .sum()
    }

    /// Logical line and byte offset within its escaped display text. Reflow
    /// keeps this anchor instead of treating a wrapped row as a stable identity.
    fn anchor(&self) -> (usize, usize) {
        let lines = self.displayed_lines();
        let mut row = 0;
        for (index, line) in lines.iter().enumerate() {
            let mut byte = 0;
            for chunk in self.chunks(line) {
                if row == self.scroll {
                    return (index, byte);
                }
                byte += chunk.len();
                row += 1;
            }
        }
        (0, 0)
    }

    fn restore_anchor(&mut self, anchor: (usize, usize)) {
        let lines = self.displayed_lines();
        let width = self.viewport_width.max(1);
        let mut row = 0;
        for (index, line) in lines.iter().enumerate() {
            let mut byte = 0;
            let chunks = word_chunks(&line.text, width);
            for (part, chunk) in chunks.iter().enumerate() {
                if index == anchor.0 && (byte + chunk.len() > anchor.1 || part + 1 == chunks.len())
                {
                    self.scroll = row;
                    return;
                }
                byte += chunk.len();
                row += 1;
            }
        }
    }

    fn clamp(&mut self) {
        let max = self
            .wrapped_len()
            .saturating_sub(self.viewport_height.max(1));
        self.scroll = self.scroll.min(max);
    }

    pub(crate) fn draw(&mut self, frame: &mut Frame) {
        if !self.open {
            return;
        }
        let area = frame.area();
        if area.width < 20 || area.height < 6 {
            theme::resize_notice(frame, "20×6 for help");
            return;
        }
        frame.render_widget(Clear, area);
        let [body, footer] =
            Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(area);
        let title = Line::from(format!(" Help · {} ", visible_text(&self.title)));
        let version = Line::styled(
            format!(" Agenturm {} ", crate::VERSION_BADGE),
            theme::muted(),
        );
        let fits = title.width() + version.width() + 3 <= usize::from(body.width);
        let mut block = crate::components::dialog(title, body.width);
        if fits {
            block = block.title_top(version.right_aligned());
        }
        let inner = block.inner(body);
        frame.render_widget(block, body);
        let searching = self.is_searching();
        let (search_area, inner) = if searching && inner.height > 1 {
            let [search, content] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
            (Some(search), content)
        } else {
            (None, inner)
        };
        if let Some(search) = search_area {
            crate::components::draw_field(
                frame,
                search,
                "Search",
                &self.query,
                "type to find help…",
                self.search_editing,
            );
        }
        let anchor = self.anchor();
        let width_changed = self.viewport_width != usize::from(inner.width);
        self.viewport_width = usize::from(inner.width);
        self.viewport_height = usize::from(inner.height);
        if width_changed {
            self.restore_anchor(anchor);
        }
        self.clamp();
        let mut lines = Vec::new();
        let displayed = self.displayed_lines();
        for line in &displayed {
            for mut chunk in self.chunks(line) {
                chunk.truncate(chunk.trim_end().len());
                lines.push(if line.heading {
                    Line::styled(chunk, heading_style())
                } else {
                    Line::from(chunk)
                });
            }
        }
        if lines.is_empty() && !self.query.trim().is_empty() {
            frame.render_widget(
                Paragraph::new("No matching help lines · Backspace or Esc").style(theme::muted()),
                inner,
            );
        } else {
            frame.render_widget(
                // Skip in usize space; Paragraph's u16 scroll would wrap long help.
                Paragraph::new(lines.into_iter().skip(self.scroll).collect::<Vec<_>>())
                    .style(surface(theme::palette().surface)),
                inner,
            );
        }
        frame.render_widget(
            Paragraph::new(crate::components::hints(
                footer,
                if footer.width >= 62 {
                    &[
                        ("↑↓ / PgUp/PgDn", "read"),
                        ("/", "search"),
                        ("Esc, F1 or ?", "close help"),
                        ("q", "quit"),
                    ]
                } else if footer.width >= 56 {
                    &[
                        ("↑↓ / PgUp/PgDn", "read"),
                        ("/", "find"),
                        ("Esc, F1 or ?", "close help"),
                        ("q", "quit"),
                    ]
                } else {
                    &[("Esc / F1", "close"), ("↑↓", "read"), ("/", "find")]
                },
                |_, _| {},
            ))
            .centered(),
            footer,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    fn long_help() -> Help {
        let mut help = Help::default();
        let mut entries = (0..50)
            .map(|index| {
                format!(
                    "Evidence {index}: {}",
                    "界e\u{301}👩🏽‍💻 retained evidence ".repeat(6)
                )
            })
            .collect::<Vec<_>>();
        entries.push("LAST HELP ENTRY".into());
        help.open("Long reference", vec![("EVIDENCE", entries)]);
        help
    }

    #[test]
    fn end_reaches_the_actual_last_body_row_at_each_size() {
        let key = |code| KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
        for (width, height) in [(120, 32), (80, 24), (60, 18), (20, 6)] {
            let mut help = long_help();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| help.draw(frame)).unwrap();
            // At the tiny help floor, keep the context title instead of colliding with it.
            assert_eq!(text(&terminal).contains(crate::VERSION_BADGE), width >= 60);
            assert_eq!(
                help.viewport_width,
                usize::from(width - if width >= 28 { 4 } else { 2 })
            );
            assert_eq!(help.viewport_height, usize::from(height - 3));
            help.key(key(KeyCode::End));
            terminal.draw(|frame| help.draw(frame)).unwrap();
            assert_eq!(help.scroll(), help.wrapped_len() - help.viewport_height);
            let last_row: String = (1..width - 1)
                .map(|x| terminal.backend().buffer()[(x, height - 3)].symbol())
                .collect();
            assert!(last_row.contains("LAST HELP ENTRY"), "{width}: {last_row}");
            assert!(text(&terminal).contains("Esc"));
            help.key(key(KeyCode::Home));
            terminal.draw(|frame| help.draw(frame)).unwrap();
            assert_eq!(help.scroll(), 0);
            assert!(text(&terminal).contains("EVIDENCE"));
            assert!(text(&terminal).contains("界"));
            assert!(text(&terminal).contains("e\u{301}"));
            assert!(text(&terminal).contains("👩🏽‍💻"));
        }
    }

    #[test]
    fn help_reflow_preserves_the_logical_reading_anchor_and_too_small_is_non_destructive() {
        let mut help = long_help();
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        terminal.draw(|frame| help.draw(frame)).unwrap();
        help.restore_anchor((15, 120));
        for (width, height) in [(80, 24), (60, 18), (19, 5), (60, 18), (120, 32)] {
            let before = help.anchor();
            let before_scroll = help.scroll();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| help.draw(frame)).unwrap();
            if width < 20 {
                assert_eq!(help.scroll(), before_scroll);
                assert_eq!(help.anchor(), before);
                assert!(text(&terminal).contains("Esc back"));
            } else {
                let after = help.anchor();
                assert_eq!(after.0, before.0, "retain the logical evidence line");
                assert!(after.1 <= before.1);
                let chunks = help.chunks(&help.lines[after.0]);
                let mut byte = 0;
                let chunk = chunks
                    .iter()
                    .find(|chunk| {
                        if byte == after.1 {
                            true
                        } else {
                            byte += chunk.len();
                            false
                        }
                    })
                    .unwrap();
                assert!(before.1 < after.1 + chunk.len());
            }
        }
        assert_eq!(
            help.key(KeyEvent::new(
                KeyCode::Esc,
                crossterm::event::KeyModifiers::NONE,
            )),
            HelpOutcome::Close
        );
        assert!(!help.is_open());
    }

    #[test]
    fn help_wraps_complete_words_and_preserves_bytes_for_reflow() {
        let text = "remain in History and press Esc";
        let chunks = word_chunks(text, 12);
        assert_eq!(chunks.concat(), text);
        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.trim_end())
                .collect::<Vec<_>>(),
            ["remain in", "History and", "press Esc"]
        );
        assert_eq!(word_chunks("👩🏽‍💻👩🏽‍💻", 2), ["👩🏽‍💻", "👩🏽‍💻"]);
    }

    #[test]
    fn headings_wrap_and_terminal_controls_are_displayed_as_text() {
        let mut help = Help::default();
        help.open(
            "Safe \x1b title",
            vec![(
                "A LONG EVIDENCE HEADING THAT MUST WRAP IN A COMPACT READER WITHOUT HIDING ITS LAST WORD",
                vec!["literal \x1b[31m, 界, e\u{301}, 👩🏽‍💻".into()],
            )],
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal.draw(|frame| help.draw(frame)).unwrap();
        let rendered = text(&terminal);
        assert!(rendered.contains("LAST WORD"));
        assert!(rendered.contains("\\u{1b}[31m"));
        assert!(!rendered.contains('\x1b'));
        if !crate::colors() {
            assert!(
                terminal
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .all(|cell| cell.fg == ratatui::style::Color::Reset
                        && cell.bg == ratatui::style::Color::Reset)
            );
        }
    }

    fn sample_help() -> Help {
        let mut help = Help::default();
        help.open(
            "Session inspector",
            vec![("PAGES", vec!["↑↓ scroll the selected pane".into()])],
        );
        help
    }

    fn plain(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
    }

    fn control(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, crossterm::event::KeyModifiers::CONTROL)
    }

    #[test]
    fn help_opens_scrolls_and_returns_without_mutating_anything_else() {
        let mut help = sample_help();
        assert!(help.is_open());
        assert_eq!(help.key(plain(KeyCode::Down)), HelpOutcome::Consumed);
        assert!(help.scroll() >= 1);
        assert_eq!(help.key(plain(KeyCode::PageDown)), HelpOutcome::Consumed);
        assert_eq!(help.key(plain(KeyCode::Home)), HelpOutcome::Consumed);
        assert_eq!(help.scroll(), 0);
        assert_eq!(help.key(plain(KeyCode::Char('?'))), HelpOutcome::Close);
        assert!(!help.is_open());
        assert_eq!(help.key(plain(KeyCode::Esc)), HelpOutcome::Ignored);
    }

    #[test]
    fn help_is_readable_at_standard_and_compact_sizes() {
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut help = sample_help();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| help.draw(frame)).unwrap();
            let text = text(&terminal);
            assert!(text.contains("Help · Session inspector"), "{width}: {text}");
            assert!(text.contains("↑↓ / PgUp/PgDn read"), "{width}: {text}");
            assert!(text.contains("F1 or ? close help"), "{width}: {text}");
            assert!(
                text.contains(if width >= 62 { "/ search" } else { "/ find" }),
                "{width}: {text}"
            );
            assert!(text.contains("q quit"), "{width}: {text}");
        }
    }

    #[test]
    fn help_search_input_filters_lines_and_keeps_literal_text_at_compact_sizes() {
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut help = Help::default();
            help.open(
                "Session review",
                vec![
                    (
                        "NAVIGATION",
                        vec![
                            "1  Agents  ·  Open the session roster".into(),
                            "2  Work log  ·  Chronological recorded actions".into(),
                        ],
                    ),
                    (
                        "DECISION ROUTES",
                        vec![
                            "N  Recorded failures  ·  Recorded failure evidence for the exact run or worker"
                                .into(),
                            "Ctrl+R / V  Review the work  ·  Chronological checks, edits and outcomes for the exact run or turn"
                                .into(),
                        ],
                    ),
                ],
            );
            assert_eq!(help.key(plain(KeyCode::Char('/'))), HelpOutcome::Consumed);
            for character in "recorded failures".chars() {
                assert_eq!(
                    help.key(plain(KeyCode::Char(character))),
                    HelpOutcome::Consumed
                );
            }
            assert_eq!(help.query(), "recorded failures");
            assert!(help.is_searching());
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| help.draw(frame)).unwrap();
            let rendered = text(&terminal);
            assert!(rendered.contains("Search"), "{width}: {rendered}");
            assert!(
                rendered.contains("recorded failures"),
                "{width}: {rendered}"
            );
            assert!(
                rendered.contains("Recorded failures"),
                "{width}: {rendered}"
            );
            assert!(
                rendered.contains("worker") || height < 12,
                "compact wrap keeps the last word visible: {width}: {rendered}"
            );
            assert!(!rendered.contains("Work log"), "{width}: {rendered}");
            assert!(!rendered.contains("1  Agents"), "{width}: {rendered}");

            // Backspace re-filters; Ctrl+U clears; Enter commits without
            // closing, and Esc always closes from the search field.
            assert_eq!(help.key(plain(KeyCode::Backspace)), HelpOutcome::Consumed);
            assert_eq!(help.query(), "recorded failure");
            assert_eq!(help.key(control(KeyCode::Char('u'))), HelpOutcome::Consumed);
            assert_eq!(help.query(), "");
            assert!(help.wrapped_len() > 0);
            assert_eq!(help.key(plain(KeyCode::Enter)), HelpOutcome::Consumed);
            assert!(!help.is_searching());
            assert_eq!(help.key(plain(KeyCode::Esc)), HelpOutcome::Close);
            assert!(!help.is_open());
        }
    }

    #[test]
    fn help_search_accepts_literal_q_and_question_mark_while_other_keys_quit_or_close() {
        let mut help = sample_help();
        assert_eq!(help.key(plain(KeyCode::Char('/'))), HelpOutcome::Consumed);
        for character in "why q?".chars() {
            assert_eq!(
                help.key(plain(KeyCode::Char(character))),
                HelpOutcome::Consumed
            );
            assert!(help.is_open());
        }
        assert_eq!(help.query(), "why q?");
        assert_eq!(help.key(plain(KeyCode::Enter)), HelpOutcome::Consumed);
        assert_eq!(help.key(plain(KeyCode::Char('q'))), HelpOutcome::Quit);
        assert_eq!(help.key(plain(KeyCode::Esc)), HelpOutcome::Close);
        assert!(!help.is_open());
        let mut help = sample_help();
        assert_eq!(help.key(plain(KeyCode::Char('q'))), HelpOutcome::Quit);
        assert_eq!(help.key(plain(KeyCode::F(1))), HelpOutcome::Close);
        assert!(!help.is_open());
        let mut help = sample_help();
        assert_eq!(help.key(plain(KeyCode::Esc)), HelpOutcome::Close);
        assert!(!help.is_open());

        // Esc closes even while search text is still being edited.
        let mut help = sample_help();
        help.key(plain(KeyCode::Char('/')));
        help.key(plain(KeyCode::Char('x')));
        assert_eq!(help.key(plain(KeyCode::Esc)), HelpOutcome::Close);
        assert!(!help.is_open());
    }
}
