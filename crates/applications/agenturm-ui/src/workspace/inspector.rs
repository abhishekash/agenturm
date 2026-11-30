//! Session inspector sections and scoped evidence readers.
//!
//! The inspector is a shell for lane-owned models. This module owns only the
//! section tab strip and the inspector frame: the Overview and Details content
//! arrives as generic panes from the application, and the Prompts section
//! delegates to the UI-04 prompt navigator through the existing
//! `WorkCommand::Prompts` request. Nothing here reads provider data or captured
//! text.

use super::command_center;
use super::navigation::{Pointer, Target};
use super::{HistorySelection, HistoryView, RecordedSession, SessionView, age};
use crate::{MIN_HEIGHT, MIN_WIDTH, label_style, theme, visible_text};
use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

/// The discoverable inspector sections. `Prompts` enters the shared
/// prompt navigator rather than reimplementing a reader here.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Tab {
    #[default]
    Overview,
    Prompts,
    Details,
    Activity,
    Mcp,
    Tools,
    Permissions,
}

impl Tab {
    const ORDER: [Tab; 7] = [
        Tab::Overview,
        Tab::Prompts,
        Tab::Details,
        Tab::Activity,
        Tab::Mcp,
        Tab::Tools,
        Tab::Permissions,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Prompts => "Prompts",
            Self::Details => "Details",
            Self::Activity => "Activity",
            Self::Mcp => "MCP",
            Self::Tools => "Tools",
            Self::Permissions => "Permissions",
        }
    }

    pub(super) fn from_view(view: SessionView) -> Option<Self> {
        match view {
            SessionView::Overview => Some(Self::Overview),
            SessionView::Details => Some(Self::Details),
            SessionView::Activity => Some(Self::Activity),
            SessionView::Mcp => Some(Self::Mcp),
            SessionView::Tools => Some(Self::Tools),
            SessionView::Permissions => Some(Self::Permissions),
            _ => None,
        }
    }

    pub(super) fn view(self) -> Option<SessionView> {
        match self {
            Self::Overview => Some(SessionView::Overview),
            Self::Details => Some(SessionView::Details),
            Self::Activity => Some(SessionView::Activity),
            Self::Mcp => Some(SessionView::Mcp),
            Self::Tools => Some(SessionView::Tools),
            Self::Permissions => Some(SessionView::Permissions),
            Self::Prompts => None,
        }
    }

    pub(super) fn next(self) -> Self {
        self.step(1)
    }

    pub(super) fn previous(self) -> Self {
        self.step(-1)
    }

    fn step(self, direction: isize) -> Self {
        let index = Self::ORDER
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default() as isize;
        let next = (index + direction).rem_euclid(Self::ORDER.len() as isize);
        Self::ORDER[next as usize]
    }
}

pub(super) struct Presentation<'a> {
    pub labels: &'a command_center::CatalogLabels,
    pub pending: bool,
    pub message: Option<&'a str>,
}

pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    view: &mut HistoryView,
    tab: Tab,
    presentation: Presentation<'_>,
    pointer: &mut Pointer,
) {
    let Presentation {
        labels,
        pending,
        message,
    } = presentation;
    let HistorySelection::Session(session, mode) = &view.selection else {
        return;
    };
    let page = &mut view.page;
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        frame.render_widget(
            Paragraph::new("Terminal too small · widen the window to inspect Agenturm")
                .centered()
                .style(theme::foreground(theme::palette().primary)),
            area,
        );
        return;
    }
    let [head, tabs, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(3),
    ])
    .areas(area);

    draw_header(frame, head, session, labels);
    draw_tabs(frame, tabs, tab, Some(pointer));

    let ui = &page.ui;
    let content_hint = if Tab::from_view(*mode) != Some(tab) {
        frame.render_widget(
            Paragraph::new(format!("Loading {}…", tab.label())).style(theme::muted()),
            body,
        );
        None
    } else if let Some(table) = page.operation_table.active(ui) {
        table.draw(frame, body, ui.selected_title().unwrap_or("Tools"));
        Some(table.key_hint().to_owned())
    } else if let Some(table) = ui.selected_evidence() {
        // The session inspector uses the page-filter empty state even when
        // its evidence table has no rows before filtering.
        let visible = ui
            .evidence_visible()
            .or_else(|| table.rows.is_empty().then_some(&[]));
        if let Some(inspection) = &ui.evidence_inspection {
            table.draw_expanded_filtered(frame, body, visible, ui.scroll, inspection);
        } else {
            table.draw_with_inspector_filtered(frame, body, visible, ui.scroll, true);
        }
        Some("↑↓ select · Enter inspect · / filter · Esc back".to_owned())
    } else {
        crate::render_selected_pane(frame, ui, body);
        None
    };

    let content = content_hint
        .as_deref()
        .unwrap_or("↑↓ read · Esc back · P prompts · ? help");
    let hints = format!("Tab/←→ sections · {content}");
    let mut footer_lines = Vec::new();
    if let Some(error) = message {
        footer_lines.push(Line::styled(visible_text(error), label_style()));
    } else if pending {
        footer_lines.push(Line::styled("Loading this section…", label_style()));
    }
    let mut pages = String::new();
    if !view.newer.is_empty() {
        pages.push_str("[ newer · ");
    }
    if ui.older_cursor().is_some() {
        pages.push_str("] older · ");
    }
    if !pages.is_empty() {
        pages.push_str("l latest · ");
    }
    let keys = format!("{pages}{hints}");
    footer_lines.push(crate::components::legend(&keys, footer));
    frame.render_widget(
        Paragraph::new(footer_lines).wrap(Wrap { trim: true }),
        footer,
    );
}

/// Renders the section tab strip with the UI-04 prompt navigator in the
/// body. The navigator owns its own reader, chooser and status line.
pub(super) fn draw_prompts(
    frame: &mut Frame,
    area: Rect,
    session: &RecordedSession,
    navigator: &mut super::prompt::PromptNavigator,
    presentation: Presentation<'_>,
    pointer: &mut Pointer,
) {
    let Presentation {
        labels,
        pending,
        message,
    } = presentation;
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        frame.render_widget(
            Paragraph::new("Terminal too small · widen the window to inspect Agenturm")
                .centered()
                .style(theme::foreground(theme::palette().primary)),
            area,
        );
        return;
    }
    let [head, tabs, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(3),
    ])
    .areas(area);
    draw_header(frame, head, session, labels);
    navigator.set_layout(area.width);
    let browsing = navigator.section_navigation_available();
    draw_tabs(frame, tabs, Tab::Prompts, browsing.then_some(pointer));
    navigator.draw(frame, body);
    let mut lines = Vec::new();
    if let Some(error) = message {
        lines.push(Line::styled(visible_text(error), label_style()));
    } else if pending
        && matches!(
            navigator.status(),
            super::prompt::PromptStatus::Loading { .. }
        )
    {
        lines.push(Line::styled("Loading this prompt page…", label_style()));
    }
    let hints = navigator.hints_for(area.width);
    let keys = if browsing {
        format!("Tab sections · {hints}")
    } else {
        hints
    };
    lines.push(crate::components::legend(&keys, footer));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), footer);
}

fn draw_header(
    frame: &mut Frame,
    head: Rect,
    session: &RecordedSession,
    labels: &command_center::CatalogLabels,
) {
    let name = visible_text(&labels.session_name(session));
    let project = project_label(session);
    let state_label = session.state.as_deref().unwrap_or("unknown");
    let context = format!(
        " {} · {} · recorded {} · {}",
        visible_text(session.provider_label()),
        visible_text(&project),
        visible_text(state_label),
        age(session.updated_at_unix_ns),
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" Session · {name}"),
                theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("   {context}"),
                if context.cell_width() + name.cell_width() + 14 <= head.width {
                    label_style()
                } else {
                    theme::muted()
                },
            ),
        ]))
        .block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(theme::foreground(theme::palette().border_subtle)),
        ),
        head,
    );
}

fn draw_tabs(frame: &mut Frame, area: Rect, current: Tab, mut pointer: Option<&mut Pointer>) {
    let full = area.width >= 58;
    let mut x = area.x;
    let mut line = Vec::new();
    for (tab, compact) in Tab::ORDER
        .into_iter()
        .zip(["Over", "Prompt", "Info", "Act", "MCP", "Tools", "Perm"])
    {
        let label = if full { tab.label() } else { compact };
        let span = crate::components::tab(label, tab == current);
        if let Some(pointer) = pointer.as_deref_mut() {
            pointer.span(area, x, &span, Target::Section(tab));
        }
        x += span.width() as u16 + 1;
        line.push(span);
        line.push(Span::raw(" "));
    }
    frame.render_widget(Paragraph::new(Line::from(line)), area);
}

fn project_label(session: &RecordedSession) -> String {
    if session.project_origin.is_none() {
        return "No recorded project".into();
    }
    let path = session.project_path.as_deref().unwrap_or("");
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn active_inspector_section_stays_visible_at_the_minimum_width() {
        for tab in Tab::ORDER {
            let mut terminal = Terminal::new(TestBackend::new(MIN_WIDTH, 1)).unwrap();
            terminal
                .draw(|frame| draw_tabs(frame, frame.area(), tab, None))
                .unwrap();
            let label: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .filter(|cell| cell.modifier.contains(Modifier::UNDERLINED))
                .map(|cell| cell.symbol())
                .collect();
            let expected = ["Over", "Prompt", "Info", "Act", "MCP", "Tools", "Perm"]
                [Tab::ORDER.iter().position(|t| *t == tab).unwrap()];
            assert_eq!(label.trim_start_matches('>'), expected);
        }
    }
}
