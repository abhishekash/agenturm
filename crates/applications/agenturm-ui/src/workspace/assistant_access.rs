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
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

/// The one concise first-use action shown inline while the selected source has
/// no assistant-reply grant. Exact source details, scope and CLI hints stay in
/// the confirmation modal opened by `a`.
pub(crate) const ENABLE_REPLIES_ACTION: &str = "Agent reply hidden · a Enable replies";

/// Concise inline access summary for Overview and Review permission states.
/// It never includes the source ID, exact scope or grant/revoke CLI commands;
/// those belong to the explicit confirmation modal only.
pub(crate) fn concise_access_summary(access: &ConversationAccess) -> &'static str {
    if access.granted {
        "Shared · a inspect or revoke"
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

#[derive(Default)]
pub(crate) struct AssistantAccess {
    access: Option<ConversationAccess>,
}

impl AssistantAccess {
    pub(crate) fn is_open(&self) -> bool {
        self.access.is_some()
    }

    pub(crate) fn open_review(&mut self, access: ConversationAccess) {
        self.access = Some(access);
    }

    pub(crate) fn close(&mut self) -> bool {
        self.access.take().is_some()
    }

    /// Escape closes; Enter confirms approval only when approval is still
    /// needed and possible; `x` confirms revocation only when a grant is
    /// currently active. Every other key while open does nothing.
    pub(crate) fn key(&mut self, code: KeyCode) -> AccessKey {
        let Some(access) = self.access.as_ref() else {
            return AccessKey::None;
        };
        match code {
            KeyCode::Esc => {
                self.access = None;
                AccessKey::Close
            }
            KeyCode::Enter if access.can_grant && !access.granted => {
                let access = access.clone();
                self.access = None;
                AccessKey::Request {
                    action: AccessAction::Approve,
                    access,
                }
            }
            KeyCode::Char('x') if access.granted => {
                let access = access.clone();
                self.access = None;
                AccessKey::Request {
                    action: AccessAction::Revoke,
                    access,
                }
            }
            _ => AccessKey::None,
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
        let [body_area, footer_area] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);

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

        let mut actions = Vec::new();
        if access.can_grant && !access.granted {
            actions.push("Enter approve");
        }
        if access.granted {
            actions.push("x revoke");
        }
        let footer = if actions.is_empty() {
            "Esc close".to_owned()
        } else {
            format!("{} · Esc cancel", actions.join(" · "))
        };
        frame.render_widget(
            Paragraph::new(Line::from(footer)).style(Style::default().add_modifier(Modifier::BOLD)),
            footer_area,
        );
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
        assert_eq!(state.key(KeyCode::Enter), AccessKey::None);
        assert_eq!(state.key(KeyCode::Char('q')), AccessKey::None);
        assert!(state.is_open());
        assert_eq!(
            state.key(KeyCode::Char('x')),
            AccessKey::Request {
                action: AccessAction::Revoke,
                access: granted,
            }
        );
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
        assert_eq!(state.key(KeyCode::Enter), AccessKey::None);
        assert_eq!(state.key(KeyCode::Char('x')), AccessKey::None);
        assert_eq!(state.key(KeyCode::Esc), AccessKey::Close);
        assert!(rendered(&state, 60, 18).is_empty());
    }
}
