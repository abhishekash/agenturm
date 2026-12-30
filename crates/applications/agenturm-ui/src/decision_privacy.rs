//! Nonblocking sensitive-access privacy notice and guidance.
//!
//! The notice is intentionally separate from enforcement and settings:
//! - the compact strip never blocks startup, setup, navigation or input;
//! - the details panel is one key away and is read-only guidance;
//! - guidance is built only from closed, static contracts (`docs/privacy.md`,
//!   `content_preview.rs`, `retention_cli.rs`, `storage_cli.rs`, and the export
//!   preview behavior in `workspace/view_io.rs`);
//! - no access binding, source/session identifier, capability, target, prompt
//!   or preview text is stored in the notice or copied into guidance.
//!
//! Native prompt reading on Linux and macOS is grant-free and remains
//! available after tool-content grant revocation. Revocation still blocks the
//! other private-content kinds for that source and does not erase history.
//! Exports can contain private recorded text and are not redacted. Retention
//! is logical deletion, not guaranteed secure erasure.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::components;
use crate::theme;

/// The closed sensitive-access operation whose guidance is requested.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessKind {
    Grant,
    Deny,
    Revoke,
    Preview,
}

/// Where the operator met the privacy boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrivacyContext {
    /// Startup / first-use compact notice.
    FirstUse,
    /// A content grant, denial, revocation or private preview outcome.
    Access(AccessKind),
    /// Export form or export preview.
    Export,
}

impl AccessKind {
    pub const fn context(self) -> PrivacyContext {
        PrivacyContext::Access(self)
    }
}

impl PrivacyContext {
    pub const fn from_access(kind: AccessKind) -> Self {
        kind.context()
    }

    /// Closed guidance for this point of use. Every field is static text.
    pub const fn guidance(self) -> PrivacyGuidance {
        match self {
            Self::FirstUse => FIRST_USE,
            Self::Access(AccessKind::Grant) => GRANT,
            Self::Access(AccessKind::Deny) => DENY,
            Self::Access(AccessKind::Revoke) => REVOKE,
            Self::Access(AccessKind::Preview) => PREVIEW,
            Self::Export => EXPORT,
        }
    }
}

/// Exact binding metadata that an access event may carry.
///
/// These fields mirror the exact local source/session/worker/turn and
/// operation references used by the content contracts. They can contain
/// private names or markers, so [`PrivacyNotice`] never retains or renders
/// them; only the closed [`AccessKind`] selects guidance.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AccessBinding {
    pub source_id: Option<String>,
    pub session_id: Option<String>,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: Option<String>,
    pub event_id: Option<String>,
    pub capability: Option<String>,
    pub target: Option<String>,
}

/// Caller-supplied view of one sensitive access event.
///
/// `binding` is deliberately not stored by [`PrivacyNotice`] and never enters
/// guidance. Callers can pass the exact event binding without risking private
/// text in the notice; `kind` alone selects the static explanation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SensitiveAccess {
    pub kind: AccessKind,
    pub binding: AccessBinding,
}

/// One guidance section rendered in the details panel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrivacySection {
    pub heading: &'static str,
    pub lines: &'static [&'static str],
}

/// Static guidance for one privacy context. All fields are `&'static str`, so
/// no caller-supplied private text can reach the rendered notice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrivacyGuidance {
    pub title: &'static str,
    pub strip: &'static str,
    pub context_note: &'static str,
    pub sections: &'static [PrivacySection],
    pub footer: &'static str,
}

const FOOTER: &str = "i / Esc close · ↑↓ PgUp/PgDn scroll · read-only; changes nothing";

static PROMPTS: PrivacySection = PrivacySection {
    heading: "Local prompts (Linux/macOS)",
    lines: &[
        "• Native prompt reading opens without a grant or enable step and remains available after tool-content grant revocation; on Linux and macOS it is independent of tool grants.",
        "• `agenturm content revoke --db <history.sqlite> --source-id <source-id>` blocks tool payloads for that source, not local prompt reading, and erases neither native logs nor retained history.",
        "• Prompts are bounded and terminal-sanitized, not heuristically secret-filtered; exact source, session and event checks still apply.",
        "• Tool inputs/results, commands, edits, telemetry and evaluations keep separate permissions.",
    ],
};

static RETENTION: PrivacySection = PrivacySection {
    heading: "Retention and cleanup",
    lines: &[
        "• Inspect saved policy: `agenturm retention status --db <history.sqlite>`",
        "• Preview cleanup only: `agenturm storage cleanup --dry-run --db <history.sqlite>`",
        "• Apply after reviewing the returned preview token: `agenturm storage cleanup --apply --use-saved --preview <token> --db <history.sqlite>`",
        "• Managed collection retains evidence indefinitely until a retention limit or cleanup removes it.",
        "• Retention is logical deletion, not guaranteed secure erasure: deleted content may remain in SQLite free pages, journals, snapshots or backups. Protect the database, native logs and backups as sensitive files.",
    ],
};

static EXPORTS: PrivacySection = PrivacySection {
    heading: "Exports and previews",
    lines: &[
        "• Press `x` for the export privacy preview; no file is created until explicit confirmation.",
        "• Exports include currently loaded selected evidence, not complete session history, and can contain sensitive recorded text.",
        "• Exports are not an additional redaction pass; review before sharing.",
        "• New files are owner-only and existing files are not overwritten.",
        "• This notice is read-only text: it changes no settings, does not widen capture and creates or widens no grant.",
    ],
};

static SECTIONS: &[PrivacySection] = &[PROMPTS, RETENTION, EXPORTS];

const FIRST_USE: PrivacyGuidance = PrivacyGuidance {
    title: "Privacy boundaries",
    strip: "local history can contain private prompts and tool output",
    context_note: "Local history can hold prompts, commands, paths and tool output. Details stay one key away and never change settings, capture or grants.",
    sections: SECTIONS,
    footer: FOOTER,
};

const GRANT: PrivacyGuidance = PrivacyGuidance {
    title: "Content grant boundaries",
    strip: "grant is exact and separate from local prompts, commands and edits",
    context_note: "This grant covers only the approved content kind for its exact source; local prompt reading and the other permissions stay separate.",
    sections: SECTIONS,
    footer: FOOTER,
};

const DENY: PrivacyGuidance = PrivacyGuidance {
    title: "Content access denied",
    strip: "content denied; no private text opens and capture stays unchanged",
    context_note: "A missing, stale or revoked grant denies private preview; no private content opens and capture or other grants are unchanged.",
    sections: SECTIONS,
    footer: FOOTER,
};

const REVOKE: PrivacyGuidance = PrivacyGuidance {
    title: "Content revoked",
    strip: "revoked content stays blocked; local prompts still open on Linux/macOS",
    context_note: "The tool-content grant for this source is revoked. Local prompt reading on Linux and macOS remains available independently of tool grants.",
    sections: SECTIONS,
    footer: FOOTER,
};

const PREVIEW: PrivacyGuidance = PrivacyGuidance {
    title: "Private preview",
    strip: "private preview can contain secrets; reading it creates no grant",
    context_note: "This preview can contain sensitive recorded text. Reading it stays local, copies nothing off the machine and creates no grant.",
    sections: SECTIONS,
    footer: FOOTER,
};

const EXPORT: PrivacyGuidance = PrivacyGuidance {
    title: "Export privacy",
    strip: "export can contain sensitive recorded text and is not redacted",
    context_note: "Exports include currently loaded selected evidence, may contain sensitive recorded text and are not redacted; no file is written until you confirm in the export preview.",
    sections: SECTIONS,
    footer: FOOTER,
};

/// Key that opens or closes the one-action-away details panel.
pub const DETAILS_KEY: char = 'i';

/// Typed, nonblocking sensitive-access notice state.
///
/// It is pure in-memory presentation state: no settings writes, no capture
/// changes, no grant creation or widening and no acknowledgment wall.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrivacyNotice {
    context: PrivacyContext,
    strip_visible: bool,
    details_open: bool,
    detail_scroll: usize,
}

impl Default for PrivacyNotice {
    fn default() -> Self {
        Self::first_use()
    }
}

impl PrivacyNotice {
    /// First-use notice: compact strip visible, details closed.
    pub fn first_use() -> Self {
        Self::new(PrivacyContext::FirstUse)
    }

    /// Notice for one point of use; binding text is intentionally discarded.
    pub fn for_access(access: &SensitiveAccess) -> Self {
        Self::new(PrivacyContext::from_access(access.kind))
    }

    pub fn new(context: PrivacyContext) -> Self {
        Self {
            context,
            strip_visible: true,
            details_open: false,
            detail_scroll: 0,
        }
    }

    pub fn context(&self) -> PrivacyContext {
        self.context
    }

    /// Update the guidance context. Only closed context metadata is stored.
    pub fn show(&mut self, context: PrivacyContext) {
        self.context = context;
        self.strip_visible = true;
    }

    /// Point the strip at one sensitive-access outcome.
    pub fn show_access(&mut self, kind: AccessKind) {
        self.show(kind.context());
    }

    /// Point the strip at export guidance without creating a file.
    pub fn show_export(&mut self) {
        self.show(PrivacyContext::Export);
    }

    /// Update from an access event without retaining its exact binding.
    pub fn observe(&mut self, access: &SensitiveAccess) {
        self.show(PrivacyContext::from_access(access.kind));
    }

    pub fn strip_visible(&self) -> bool {
        self.strip_visible
    }

    pub fn details_open(&self) -> bool {
        self.details_open
    }

    pub fn active(&self) -> bool {
        self.strip_visible || self.details_open
    }

    /// Open details at the top, one action away from the compact strip.
    pub fn open_details(&mut self) {
        self.details_open = true;
        self.detail_scroll = 0;
    }

    pub fn close_details(&mut self) {
        self.details_open = false;
        self.detail_scroll = 0;
    }

    /// Dismiss both the compact strip and details. This is presentation-only.
    pub fn dismiss(&mut self) {
        self.strip_visible = false;
        self.details_open = false;
        self.detail_scroll = 0;
    }

    /// Handle one key. Returns `true` only when the notice consumed the key.
    ///
    /// While only the compact strip is visible, ordinary keys are never
    /// consumed; the strip is nonblocking. `i` opens details. While details
    /// are open, `i`/Esc close and navigation keys scroll the guidance.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return false;
        }
        self.handle_code(key.code)
    }

    pub fn handle_code(&mut self, code: KeyCode) -> bool {
        if self.details_open {
            match code {
                KeyCode::Esc | KeyCode::Char(DETAILS_KEY) => {
                    self.close_details();
                    true
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.detail_scroll = self.detail_scroll.saturating_add(1);
                    true
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.detail_scroll = self.detail_scroll.saturating_sub(1);
                    true
                }
                KeyCode::PageDown => {
                    self.detail_scroll = self.detail_scroll.saturating_add(8);
                    true
                }
                KeyCode::PageUp => {
                    self.detail_scroll = self.detail_scroll.saturating_sub(8);
                    true
                }
                KeyCode::Home => {
                    self.detail_scroll = 0;
                    true
                }
                KeyCode::End => {
                    self.detail_scroll = usize::MAX / 2;
                    true
                }
                _ => false,
            }
        } else if self.strip_visible && code == KeyCode::Char(DETAILS_KEY) {
            self.open_details();
            true
        } else {
            false
        }
    }

    /// Draw the compact strip into `area` (typically one bottom row).
    pub fn draw_strip(&self, frame: &mut Frame, area: Rect) {
        if !self.strip_visible || area.is_empty() {
            return;
        }
        let guidance = self.context.guidance();
        let style = crate::surface(theme::palette().surface);
        let hint = " i details ";
        let hint_width = Span::raw(hint).width() as u16;
        if area.width <= hint_width {
            let text = theme::clip_cells(
                &format!(" Privacy · {}", guidance.strip),
                usize::from(area.width),
            );
            frame.render_widget(
                Paragraph::new(Line::styled(text, theme::muted())).style(style),
                area,
            );
            return;
        }
        let [left, right] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(hint_width)]).areas(area);
        let text = format!(" Privacy · {}", guidance.strip);
        let text = theme::clip_cells(&text, usize::from(left.width));
        frame.render_widget(
            Paragraph::new(Line::styled(text, theme::muted())).style(style),
            left,
        );
        frame.render_widget(
            Paragraph::new(Line::styled(hint, components::key())).style(style),
            right,
        );
    }

    /// Draw the compact strip on the bottom row of the frame.
    pub fn draw_strip_bottom(&self, frame: &mut Frame) {
        let area = frame.area();
        if area.height == 0 {
            return;
        }
        self.draw_strip(frame, Rect::new(area.x, area.bottom() - 1, area.width, 1));
    }

    /// Draw the details overlay when open. Details are read-only and scrolling
    /// stays local to the notice.
    pub fn draw_details(&mut self, frame: &mut Frame) {
        if !self.details_open {
            return;
        }
        let area = frame.area();
        if area.width < 24 || area.height < 8 {
            let text = theme::clip_cells(" Privacy details · i/Esc close", usize::from(area.width));
            frame.render_widget(
                Paragraph::new(text).style(crate::surface(theme::palette().surface)),
                area,
            );
            return;
        }
        let width = area.width.saturating_sub(4).min(104);
        let height = area.height.saturating_sub(2).min(46);
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        components::open_overlay(frame, area, popup);
        let guidance = self.context.guidance();
        let style = crate::surface(theme::palette().surface);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(format!(" Privacy · {} ", guidance.title))
            .title_style(crate::heading_style())
            .border_style(theme::foreground(theme::palette().primary))
            .style(style);
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let [body, footer] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);
        let width = usize::from(body.width.max(1));
        let mut lines: Vec<Line<'static>> = Vec::new();
        for wrapped in theme::wrap_cells(guidance.context_note, width) {
            lines.push(Line::from(wrapped));
        }
        lines.push(Line::default());
        for section in guidance.sections {
            for wrapped in theme::wrap_cells(section.heading, width) {
                lines.push(Line::styled(wrapped, crate::heading_style()));
            }
            for text in section.lines {
                for wrapped in theme::wrap_cells(text, width) {
                    lines.push(Line::from(wrapped));
                }
            }
            lines.push(Line::default());
        }
        let _ = lines.pop();
        let max_scroll = lines.len().saturating_sub(usize::from(body.height));
        self.detail_scroll = self.detail_scroll.min(max_scroll);
        let visible: Vec<Line<'static>> = lines
            .into_iter()
            .skip(self.detail_scroll)
            .take(usize::from(body.height))
            .collect();
        frame.render_widget(Paragraph::new(visible).style(style), body);
        let footer_text = format!(" {} ", theme::clip_cells(guidance.footer, width));
        frame.render_widget(
            Paragraph::new(Line::styled(footer_text, theme::muted())).style(style),
            footer,
        );
    }

    /// Draw the open details overlay, else the compact bottom strip.
    pub fn draw(&mut self, frame: &mut Frame) {
        if self.details_open {
            self.draw_details(frame);
        } else if self.strip_visible {
            self.draw_strip_bottom(frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn rendered<F>(width: u16, height: u16, draw: F) -> String
    where
        F: FnOnce(&mut Frame),
    {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(draw).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Join wrapped text without whitespace or panel borders so a phrase split
    /// at a cell boundary still matches its source string.
    fn unbroken(text: &str) -> String {
        text.chars()
            .filter(|character| {
                !character.is_whitespace()
                    && !matches!(
                        character,
                        '│' | '┌' | '┐' | '└' | '┘' | '─' | '├' | '┤' | '┬' | '┴' | '┼'
                    )
            })
            .collect()
    }

    fn guidance_text(context: PrivacyContext) -> String {
        let guidance = context.guidance();
        let mut text = format!(
            "{} {} {} {}",
            guidance.title, guidance.strip, guidance.context_note, guidance.footer
        );
        for section in guidance.sections {
            text.push(' ');
            text.push_str(section.heading);
            for line in section.lines {
                text.push(' ');
                text.push_str(line);
            }
        }
        text
    }

    fn canary_access(kind: AccessKind, marker: &str) -> SensitiveAccess {
        SensitiveAccess {
            kind,
            binding: AccessBinding {
                source_id: Some(format!("{marker}-SOURCE-CANARY")),
                session_id: Some(format!("{marker}-SESSION-CANARY")),
                worker_id: Some(format!("{marker}-WORKER-CANARY")),
                turn_id: Some(format!("{marker}-TURN-CANARY")),
                operation_id: Some(format!("{marker}-OPERATION-CANARY")),
                event_id: Some(format!("{marker}-EVENT-CANARY")),
                capability: Some(format!("{marker}-CAPABILITY-CANARY")),
                target: Some(format!("{marker}-TARGET-CANARY")),
            },
        }
    }

    fn binding_canaries(access: &SensitiveAccess) -> Vec<String> {
        let b = &access.binding;
        [
            &b.source_id,
            &b.session_id,
            &b.worker_id,
            &b.turn_id,
            &b.operation_id,
            &b.event_id,
            &b.capability,
            &b.target,
        ]
        .into_iter()
        .flatten()
        .cloned()
        .collect()
    }

    #[test]
    fn first_use_strip_is_compact_nonblocking_and_details_are_one_key_away() {
        let mut notice = PrivacyNotice::first_use();
        assert!(notice.strip_visible() && !notice.details_open() && notice.active());

        for (width, height) in [(80, 24), (60, 18)] {
            let text = rendered(width, height, |frame| {
                notice.draw_strip_bottom(frame);
            });
            let compact = flat(&text);
            assert!(
                compact.contains("Privacy · local history"),
                "{width}x{height}: {compact:?}"
            );
            if width >= 80 {
                assert!(
                    compact.contains("local history can contain private prompts and tool output"),
                    "{width}x{height}: {compact:?}"
                );
            }
            assert!(compact.contains("i details"), "{width}: {compact}");
        }

        // The strip never consumes ordinary workspace keys or blocks input.
        for code in [
            KeyCode::Esc,
            KeyCode::Enter,
            KeyCode::Down,
            KeyCode::Char('x'),
            KeyCode::Char('p'),
        ] {
            assert!(!notice.handle_key(key(code)));
            assert!(notice.strip_visible() && !notice.details_open());
        }
        assert!(!notice.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL)));

        assert!(notice.handle_key(key(KeyCode::Char('i'))));
        assert!(notice.details_open());
        assert!(notice.strip_visible());

        let raw = guidance_text(PrivacyContext::FirstUse);
        for expected in [
            "Native prompt reading opens without a grant or enable step and remains available after tool-content grant revocation; on Linux and macOS it is independent of tool grants.",
            "agenturm content revoke --db <history.sqlite> --source-id <source-id>",
            "blocks tool payloads for that source, not local prompt reading, and erases neither native logs nor retained history.",
            "bounded and terminal-sanitized, not heuristically secret-filtered",
            "Tool inputs/results, commands, edits, telemetry and evaluations keep separate permissions.",
            "agenturm retention status --db <history.sqlite>",
            "agenturm storage cleanup --dry-run --db <history.sqlite>",
            "agenturm storage cleanup --apply --use-saved --preview <token> --db <history.sqlite>",
            "logical deletion, not guaranteed secure erasure",
            "SQLite free pages, journals, snapshots or backups",
            "Press `x` for the export privacy preview; no file is created until explicit confirmation.",
            "currently loaded selected evidence, not complete session history",
            "can contain sensitive recorded text",
            "not an additional redaction pass",
            "New files are owner-only and existing files are not overwritten.",
            "changes no settings, does not widen capture and creates or widens no grant",
        ] {
            assert!(raw.contains(expected), "missing {expected:?} in:\n{raw}");
        }
        let details = rendered(120, 40, |frame| notice.draw_details(frame));
        let details_joined = unbroken(&details);
        for expected in [
            "Local prompts (Linux/macOS)",
            "without a grant or enable step",
            "independent of tool grants",
            "agenturm content revoke --db <history.sqlite> --source-id <source-id>",
            "blocks tool payloads for that source, not local prompt reading",
            "Retention and cleanup",
            "agenturm retention status --db <history.sqlite>",
            "agenturm storage cleanup --dry-run --db <history.sqlite>",
            "logical deletion, not guaranteed secure erasure",
            "Exports and previews",
            "not an additional redaction pass",
            "owner-only",
            "existing files are not overwritten",
            "changes no settings, does not widen capture and creates or widens no grant",
        ] {
            assert!(
                details_joined.contains(&unbroken(expected)),
                "missing {expected:?} in:\n{details}"
            );
        }

        // Details stay readable at compact sizes with local scrolling.
        let compact = flat(&rendered(60, 18, |frame| notice.draw_details(frame)));
        assert!(compact.contains("Local prompts"));
        assert!(compact.contains("i / Esc close"));
        for _ in 0..16 {
            assert!(notice.handle_code(KeyCode::PageDown));
            let _ = rendered(60, 18, |frame| notice.draw_details(frame));
        }
        let bottom = rendered(60, 18, |frame| notice.draw_details(frame));
        let bottom_joined = unbroken(&bottom);
        assert!(bottom_joined.contains("Exportsandpreviews"), "{bottom}");
        assert!(bottom_joined.contains("changesnosettings"), "{bottom}");

        // Closing details returns to the strip without losing it.
        assert!(notice.handle_key(key(KeyCode::Esc)));
        assert!(!notice.details_open() && notice.strip_visible());
        notice.dismiss();
        assert!(!notice.active() && !notice.strip_visible() && !notice.details_open());
    }

    #[test]
    fn grant_deny_revoke_and_preview_with_canaries_never_enter_guidance() {
        let contexts = [
            (AccessKind::Grant, "CANARY_GRANT"),
            (AccessKind::Deny, "CANARY_DENY"),
            (AccessKind::Revoke, "CANARY_REVOKE"),
            (AccessKind::Preview, "CANARY_PREVIEW_BODY"),
        ];
        for (kind, marker) in contexts {
            let access = canary_access(kind, marker);
            let canaries = binding_canaries(&access);
            let mut notice = PrivacyNotice::for_access(&access);
            let context = PrivacyContext::from_access(kind);
            assert_eq!(notice.context(), context);

            // The notice never retains binding text, even in its debug state.
            let state = format!("{notice:?}");
            let guidance = guidance_text(context);
            for canary in &canaries {
                assert!(
                    !guidance.contains(canary),
                    "{marker}: guidance copied private binding {canary}"
                );
                assert!(
                    !state.contains(canary),
                    "{marker}: notice state retained private binding {canary}"
                );
            }
            assert!(!guidance.to_ascii_lowercase().contains("canary"));

            for (width, height) in [(120, 40), (80, 24), (60, 18)] {
                let strip = rendered(width, height, |frame| notice.draw_strip_bottom(frame));
                assert!(strip.to_ascii_lowercase().contains("privacy"));
                notice.open_details();
                let details = rendered(width, height, |frame| notice.draw_details(frame));
                notice.close_details();
                for canary in &canaries {
                    assert!(
                        !strip.contains(canary),
                        "{marker} strip at {width}x{height} leaked {canary}:\n{strip}"
                    );
                    assert!(
                        !details.contains(canary),
                        "{marker} details at {width}x{height} leaked {canary}:\n{details}"
                    );
                }
                assert!(!strip.to_ascii_lowercase().contains("canary"));
                assert!(!details.to_ascii_lowercase().contains("canary"));
            }

            // Negative control: the same checks reject a leaked canary.
            let leaked = format!("{} {}", guidance_text(context), canaries[0]);
            assert!(leaked.to_ascii_lowercase().contains("canary"));
            let leaked_preview = format!("{} {}", guidance_text(context), marker);
            assert!(leaked_preview.contains(marker));
        }

        // Export guidance has the same no-leak contract.
        let access = canary_access(AccessKind::Preview, "CANARY_EXPORT");
        let mut export_notice = PrivacyNotice::new(PrivacyContext::Export);
        assert_eq!(export_notice.context(), PrivacyContext::Export);
        let text = flat(&rendered(120, 24, |frame| {
            export_notice.draw_strip_bottom(frame);
        }));
        assert!(
            text.contains("export can contain sensitive recorded text and is not redacted"),
            "{text:?}"
        );
        for canary in binding_canaries(&access) {
            assert!(!text.contains(&canary));
        }
        export_notice.open_details();
        let export = flat(&rendered(120, 40, |frame| {
            export_notice.draw_details(frame);
        }));
        assert!(export.contains("Export privacy"));
        assert!(export.contains("not an additional redaction pass"));
        for canary in binding_canaries(&access) {
            assert!(!export.contains(&canary));
        }
        // Observing a preview event switches to Preview guidance without
        // retaining the event binding.
        let mut observed = PrivacyNotice::new(PrivacyContext::Export);
        observed.observe(&access);
        assert_eq!(
            observed.context(),
            PrivacyContext::from_access(AccessKind::Preview)
        );
        assert!(!format!("{observed:?}").contains("CANARY_EXPORT"));
    }

    #[test]
    fn each_context_has_a_read_only_retention_route_and_clear_next_guidance() {
        let kinds = [
            AccessKind::Grant,
            AccessKind::Deny,
            AccessKind::Revoke,
            AccessKind::Preview,
        ];
        let mut contexts: Vec<PrivacyContext> =
            kinds.into_iter().map(PrivacyContext::from_access).collect();
        contexts.extend([PrivacyContext::FirstUse, PrivacyContext::Export]);

        for context in contexts {
            let guidance = context.guidance();
            assert!(!guidance.title.is_empty() && !guidance.strip.is_empty());
            let text = guidance_text(context);
            assert!(text.contains("agenturm retention status --db <history.sqlite>"));
            assert!(text.contains("agenturm storage cleanup --dry-run --db <history.sqlite>"));
            assert!(text.contains("logical deletion, not guaranteed secure erasure"));
            assert!(text.contains("changes no settings"));
            assert!(text.contains("does not widen capture"));
            assert!(text.contains("creates or widens no grant"));
            assert!(!text.contains("retention set"));
            assert!(!text.contains("storage configure"));
            assert!(!text.contains("AGENTURM_INFER_TASK_NAMES"));
            assert!(!text.contains("metadata-only mode"));
            // Guidance has no authority to widen or mutate anything.
            let mut notice = PrivacyNotice::new(context);
            let before = notice.clone();
            notice.open_details();
            notice.close_details();
            notice.dismiss();
            assert_eq!(before.context(), notice.context());
        }

        // Context-specific first-use and revoke wording states what persists.
        let first = guidance_text(PrivacyContext::FirstUse);
        assert!(first.contains("Local history"));
        assert!(first.contains("never change settings, capture or grants"));
        let revoke = guidance_text(PrivacyContext::from_access(AccessKind::Revoke));
        assert!(revoke.contains(
            "Local prompt reading on Linux and macOS remains available independently of tool grants"
        ));
        let grant = guidance_text(PrivacyContext::from_access(AccessKind::Grant));
        assert!(grant.contains("only the approved content kind for its exact source"));
        let deny = guidance_text(PrivacyContext::from_access(AccessKind::Deny));
        assert!(deny.contains("denies private preview"));
        let preview = guidance_text(PrivacyContext::from_access(AccessKind::Preview));
        assert!(preview.contains("creates no grant"));
    }

    #[test]
    fn all_contexts_render_compactly_without_private_content() {
        for context in [
            PrivacyContext::FirstUse,
            PrivacyContext::from_access(AccessKind::Grant),
            PrivacyContext::from_access(AccessKind::Deny),
            PrivacyContext::from_access(AccessKind::Revoke),
            PrivacyContext::from_access(AccessKind::Preview),
            PrivacyContext::Export,
        ] {
            let notice = PrivacyNotice::new(context);
            for (width, height) in [(120, 40), (80, 24), (60, 18), (38, 8)] {
                let text = rendered(width, height, |frame| {
                    notice.draw_strip_bottom(frame);
                });
                if width >= 22 {
                    assert!(
                        flat(&text).contains("i details"),
                        "{} at {width}x{height} lost the details hint:\n{text}",
                        context.guidance().title
                    );
                }
            }
            let mut open = PrivacyNotice::new(context);
            open.open_details();
            for (width, height) in [(120, 40), (80, 24), (60, 18), (24, 8)] {
                let _ = rendered(width, height, |frame| open.draw_details(frame));
            }
        }
    }
}
