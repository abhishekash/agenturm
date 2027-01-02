//! Explicit confirmation modal for the separate assistant-reply grant.
//!
//! The modal carries only source-scoped disclosure metadata. It never holds or
//! paints private answer text, and it never infers assistant access from prompt
//! access or a provider-name branch.

use crate::workbench::ConversationAccess;
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

/// The one concise first-use action shown inline while the selected source has
/// no assistant-reply grant. Exact source details, scope and CLI hints stay in
/// the confirmation modal opened by `a`.
#[allow(dead_code)] // Shared concise copy used by Review tests and split-pane callers.
pub(crate) const ENABLE_REPLIES_ACTION: &str = "Agent reply hidden · a Enable replies";

/// Concise inline action summary when an exact source's assistant replies are
/// already shared; detailed scope and CLI revocation stay in the modal.
pub(crate) const SHARED_ACCESS_ACTION: &str = "Shared · a inspect or revoke";

/// Concise inline access summary for Overview and Review permission states.
/// It never includes the source ID, exact scope or grant/revoke CLI commands;
/// those belong to the explicit confirmation modal only.
#[allow(dead_code)]
pub(crate) fn concise_access_summary(access: &ConversationAccess) -> &'static str {
    if access.granted {
        SHARED_ACCESS_ACTION
    } else if access.can_grant {
        ENABLE_REPLIES_ACTION
    } else {
        "Unavailable · a inspect"
    }
}

/// The explicit action confirmed from the access review modal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AccessAction {
    Approve,
    Revoke,
}

/// What one key did in the access review modal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AccessKey {
    None,
    Close,
    Request {
        action: AccessAction,
        access: ConversationAccess,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AccessControl {
    Approve,
    Revoke,
    Cancel,
}

#[derive(Default)]
pub(crate) struct AssistantAccess {
    access: Option<ConversationAccess>,
    focus: usize,
    notice: Option<&'static str>,
}

impl AssistantAccess {
    pub(crate) fn is_open(&self) -> bool {
        self.access.is_some()
    }

    pub(crate) fn open_review(&mut self, access: ConversationAccess) {
        self.notice = None;
        self.access = Some(access);
        self.reset_focus();
    }

    fn controls(&self) -> Vec<AccessControl> {
        let Some(access) = self.access.as_ref() else {
            return Vec::new();
        };
        let mut controls = Vec::new();
        if access.can_grant && !access.granted {
            controls.push(AccessControl::Approve);
        }
        if access.granted {
            controls.push(AccessControl::Revoke);
        }
        controls.push(AccessControl::Cancel);
        controls
    }

    fn reset_focus(&mut self) {
        let controls = self.controls();
        // Default to the non-destructive choice: approval when needed, cancel
        // otherwise. Tab / Shift+Tab reaches every visible control.
        self.focus = controls
            .iter()
            .position(|control| *control == AccessControl::Approve)
            .or_else(|| {
                controls
                    .iter()
                    .position(|control| *control == AccessControl::Cancel)
            })
            .unwrap_or(0);
    }

    pub(crate) fn close(&mut self) -> bool {
        self.notice = None;
        self.focus = 0;
        self.access.take().is_some()
    }

    /// Modal ownership: Esc closes one layer, Tab / Shift+Tab moves between
    /// visible controls, Enter activates the focused control, and legacy x
    /// still revokes an active grant. Other keys explain themselves instead of
    /// silently doing nothing; q never reaches the shell while open.
    pub(crate) fn key(&mut self, code: KeyCode) -> AccessKey {
        let Some(access) = self.access.as_ref() else {
            return AccessKey::None;
        };
        let controls = self.controls();
        match code {
            KeyCode::Esc => {
                self.access = None;
                self.notice = None;
                AccessKey::Close
            }
            KeyCode::Tab | KeyCode::BackTab => {
                if controls.is_empty() {
                    self.focus = 0;
                } else if code == KeyCode::Tab {
                    self.focus = (self.focus + 1) % controls.len();
                } else {
                    self.focus = (self.focus + controls.len() - 1) % controls.len();
                }
                self.notice = None;
                AccessKey::None
            }
            KeyCode::Enter => {
                match controls
                    .get(self.focus)
                    .copied()
                    .unwrap_or(AccessControl::Cancel)
                {
                    AccessControl::Approve if access.can_grant && !access.granted => {
                        let access = access.clone();
                        self.access = None;
                        self.notice = None;
                        AccessKey::Request {
                            action: AccessAction::Approve,
                            access,
                        }
                    }
                    AccessControl::Revoke if access.granted => {
                        let access = access.clone();
                        self.access = None;
                        self.notice = None;
                        AccessKey::Request {
                            action: AccessAction::Revoke,
                            access,
                        }
                    }
                    _ => {
                        self.access = None;
                        self.notice = None;
                        AccessKey::Close
                    }
                }
            }
            KeyCode::Char('x') if access.granted => {
                let access = access.clone();
                self.access = None;
                self.notice = None;
                AccessKey::Request {
                    action: AccessAction::Revoke,
                    access,
                }
            }
            KeyCode::Char('x') => {
                self.notice = Some("Revoke is unavailable; no reply grant is active");
                AccessKey::None
            }
            KeyCode::Char('q') => {
                self.notice = Some("Permission modal owns keys; Esc cancels, Tab moves");
                AccessKey::None
            }
            _ => {
                self.notice = Some("Use Tab to move, Enter to activate, Esc to cancel");
                AccessKey::None
            }
        }
    }

    /// Draw the full-screen access review modal. The confirmation line is
    /// reserved at the bottom so it stays visible at 60x18 and 80x24.
    pub(crate) fn draw(&self, frame: &mut Frame) {
        let Some(access) = self.access.as_ref() else {
            return;
        };
        let area = frame.area();
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .title(" Agent reply access ")
                .border_style(Style::default().add_modifier(Modifier::BOLD)),
            area,
        );
        if area.width < 2 || area.height < 2 {
            return;
        }
        let inner = Rect::new(
            area.x + 1,
            area.y + 1,
            area.width.saturating_sub(2),
            area.height.saturating_sub(2),
        );
        let footer_height = if self.notice.is_some() { 2 } else { 1 };
        let [body_area, footer_area] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(footer_height)]).areas(inner);

        let status = if access.granted {
            "Shared for this exact source"
        } else if access.can_grant {
            "Not shared · explicit approval required"
        } else {
            "Unavailable for this source"
        };
        let mut lines = vec![
            Line::from(format!(
                "Source: {} · {}",
                access.source_label, access.source_id
            )),
            Line::from(format!("Kind: {}", access.content_kind)),
            Line::from(format!("Status: {status}")),
            Line::from(format!("Permits: {}", access.permits)),
            Line::from(format!("Revoke: {}", access.revoke_hint)),
        ];
        if access.can_grant && !access.granted && !access.grant_hint.trim().is_empty() {
            lines.push(Line::from(format!("Grant: {}", access.grant_hint)));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: true })
                .style(Style::default()),
            body_area,
        );

        let controls = self.controls();
        let mut spans = Vec::new();
        for (index, control) in controls.iter().enumerate() {
            if !spans.is_empty() {
                spans.push(Span::raw(" · "));
            }
            let label = match control {
                AccessControl::Approve => "Enter approve",
                AccessControl::Revoke => "x revoke",
                AccessControl::Cancel if controls.len() == 1 => "Esc close",
                AccessControl::Cancel => "Esc cancel",
            };
            let style = if index == self.focus {
                Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
            } else {
                Style::default().add_modifier(Modifier::BOLD)
            };
            spans.push(Span::styled(label, style));
        }
        let mut footer_lines = vec![Line::from(spans)];
        if let Some(notice) = self.notice {
            footer_lines.push(Line::from(Span::styled(
                notice,
                Style::default().add_modifier(Modifier::ITALIC),
            )));
        }
        frame.render_widget(Paragraph::new(footer_lines), footer_area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const SOURCE_ID: &str = "harness.ux33.conversation";
    const SOURCE_LABEL: &str = "Configured source";
    const KIND: &str = "opencode.assistant_text";
    const PERMITS: &str = "Shows visible agent answer text from this exact local source only (harness.ux33.conversation). Prompts remain separate; no reasoning or tool output; read-only local source.";
    const REVOKE: &str = "agenturm content revoke --kind opencode.assistant_text --source-id harness.ux33.conversation --config <sources.json> --db <history.sqlite>";
    const GRANT: &str = "agenturm content grant --kind opencode.assistant_text --source-id harness.ux33.conversation --config <sources.json> --db <history.sqlite>";

    fn access(can_grant: bool, granted: bool) -> ConversationAccess {
        ConversationAccess {
            source_id: SOURCE_ID.into(),
            content_kind: KIND.into(),
            source_label: SOURCE_LABEL.into(),
            permits: PERMITS.into(),
            revoke_hint: REVOKE.into(),
            grant_hint: GRANT.into(),
            can_grant,
            granted,
        }
    }

    fn rendered(state: &AssistantAccess, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let buffer = terminal.draw(|frame| state.draw(frame)).unwrap().buffer;
        let mut text = String::new();
        for row in buffer.content().chunks(usize::from(buffer.area.width)) {
            let symbols = row.iter().map(|cell| cell.symbol()).collect::<String>();
            let interior = symbols
                .chars()
                .skip(1)
                .take(usize::from(width.saturating_sub(2)))
                .collect::<String>();
            text.push_str(&interior);
            text.push(' ');
        }
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn modal_requires_explicit_confirmation_and_ignores_other_keys() {
        let mut state = AssistantAccess::default();
        assert!(!state.is_open());
        assert_eq!(state.key(KeyCode::Enter), AccessKey::None);
        assert_eq!(state.key(KeyCode::Esc), AccessKey::None);
        assert!(rendered(&state, 80, 24).is_empty());

        let review = access(true, false);
        state.open_review(review.clone());
        assert!(state.is_open());
        assert_eq!(state.key(KeyCode::Char('q')), AccessKey::None);
        assert_eq!(state.key(KeyCode::Char('x')), AccessKey::None);
        assert!(state.is_open());
        assert_eq!(
            state.key(KeyCode::Enter),
            AccessKey::Request {
                action: AccessAction::Approve,
                access: review.clone(),
            }
        );
        assert!(!state.is_open());

        state.open_review(review);
        assert_eq!(state.key(KeyCode::Esc), AccessKey::Close);
        assert!(!state.is_open());
        assert_eq!(state.key(KeyCode::Esc), AccessKey::None);

        let granted = access(false, true);
        state.open_review(granted.clone());
        // The destructive control is reached deliberately with Tab; the
        // default focus is Cancel so Enter never revokes implicitly.
        assert_eq!(state.key(KeyCode::Char('q')), AccessKey::None);
        assert!(state.is_open());
        assert_eq!(state.key(KeyCode::Tab), AccessKey::None);
        assert_eq!(
            state.key(KeyCode::Enter),
            AccessKey::Request {
                action: AccessAction::Revoke,
                access: granted.clone(),
            }
        );
        assert!(!state.is_open());

        state.open_review(granted);
        assert_eq!(state.key(KeyCode::Enter), AccessKey::Close);
        assert!(!state.is_open());
    }

    #[test]
    fn permissions_modal_owns_keys_tab_moves_controls_and_notice_explains() {
        let mut state = AssistantAccess::default();
        state.open_review(access(true, false));
        // Enter approves when Approve is focused; Tab moves to Cancel.
        assert_eq!(state.key(KeyCode::Tab), AccessKey::None);
        assert_eq!(state.key(KeyCode::Enter), AccessKey::Close);
        assert!(!state.is_open());

        state.open_review(access(true, false));
        assert_eq!(state.key(KeyCode::Char('q')), AccessKey::None);
        assert!(state.is_open());
        let text = rendered(&state, 80, 24);
        assert!(text.contains("Permission modal owns keys"), "{text}");
        assert_eq!(state.key(KeyCode::Esc), AccessKey::Close);
        assert!(!state.is_open());
    }

    #[test]
    fn approval_modal_shows_exact_source_scope_and_actions_at_review_sizes() {
        let mut state = AssistantAccess::default();
        state.open_review(access(true, false));
        for (width, height) in [(80, 24), (60, 18)] {
            let text = rendered(&state, width, height);
            assert!(
                text.contains("Agent reply access"),
                "{width}x{height}: {text}"
            );
            assert!(text.contains(SOURCE_ID), "{width}x{height}: {text}");
            assert!(text.contains(SOURCE_LABEL), "{width}x{height}: {text}");
            assert!(
                text.contains("Kind: opencode.assistant_text"),
                "{width}x{height}: {text}"
            );
            assert!(text.contains(PERMITS), "{width}x{height}: {text}");
            assert!(text.contains(REVOKE), "{width}x{height}: {text}");
            assert!(text.contains(GRANT), "{width}x{height}: {text}");
            assert!(
                text.contains("Enter approve · Esc cancel"),
                "{width}x{height}: {text}"
            );
            assert!(!text.contains("x revoke"), "{width}x{height}: {text}");
            assert!(!text.contains("PRIVATE_REPLY_BODY_SENTINEL"), "{text}");
        }
    }

    #[test]
    fn concise_access_summary_is_actionable_without_source_or_cli_clutter() {
        assert_eq!(
            ENABLE_REPLIES_ACTION,
            "Agent reply hidden · a Enable replies"
        );
        let first_use = concise_access_summary(&access(true, false));
        assert_eq!(first_use, ENABLE_REPLIES_ACTION);
        let granted = concise_access_summary(&access(false, true));
        assert!(granted.contains("a inspect or revoke"), "{granted}");
        let unavailable = concise_access_summary(&access(false, false));
        assert!(unavailable.contains("Unavailable"), "{unavailable}");
        for summary in [first_use, granted, unavailable] {
            assert!(!summary.contains(SOURCE_ID), "{summary}");
            assert!(!summary.contains(KIND), "{summary}");
            assert!(!summary.contains("agenturm content"), "{summary}");
            assert!(!summary.contains("--source-id"), "{summary}");
        }
    }

    #[test]
    fn revoke_modal_shows_revoke_confirmation_and_unavailable_is_closable_only() {
        let mut state = AssistantAccess::default();
        state.open_review(access(false, true));
        for (width, height) in [(80, 24), (60, 18)] {
            let text = rendered(&state, width, height);
            assert!(text.contains(SOURCE_ID), "{width}x{height}: {text}");
            assert!(text.contains(PERMITS), "{width}x{height}: {text}");
            assert!(text.contains(REVOKE), "{width}x{height}: {text}");
            assert!(
                text.contains("x revoke · Esc cancel"),
                "{width}x{height}: {text}"
            );
            assert!(!text.contains("Enter approve"), "{width}x{height}: {text}");
        }

        state.open_review(access(false, false));
        let unavailable = rendered(&state, 60, 18);
        assert!(
            unavailable.contains("Unavailable for this source"),
            "{unavailable}"
        );
        assert!(unavailable.contains("Esc close"), "{unavailable}");
        assert_eq!(state.key(KeyCode::Char('x')), AccessKey::None);
        assert!(state.is_open());
        assert_eq!(state.key(KeyCode::Esc), AccessKey::Close);
        assert!(rendered(&state, 60, 18).is_empty());
    }
}
