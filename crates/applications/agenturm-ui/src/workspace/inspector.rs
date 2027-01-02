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
    Changes,
    Activity,
    Usage,
    Details,
    Mcp,
    Tools,
    Permissions,
}

impl Tab {
    /// Everyday primary sections. Specialist sections (Details, MCP, Tools,
    /// Permissions, metrics, review) remain reachable through Inspect and
    /// direct keys without taking space in the primary strip.
    pub(super) const ORDER: [Tab; 5] = [
        Tab::Overview,
        Tab::Prompts,
        Tab::Changes,
        Tab::Activity,
        Tab::Usage,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Prompts => "Prompts",
            Self::Changes => "Changes",
            Self::Activity => "Activity",
            Self::Usage => "Usage",
            Self::Details => "Details",
            Self::Mcp => "MCP",
            Self::Tools => "Tools",
            Self::Permissions => "Permissions",
        }
    }

    pub(super) fn from_view(view: SessionView) -> Option<Self> {
        match view {
            SessionView::Overview => Some(Self::Overview),
            SessionView::Details => Some(Self::Details),
            SessionView::Changes => Some(Self::Changes),
            SessionView::Activity => Some(Self::Activity),
            SessionView::Usage => Some(Self::Usage),
            SessionView::Mcp => Some(Self::Mcp),
            SessionView::Tools => Some(Self::Tools),
            SessionView::Permissions => Some(Self::Permissions),
            _ => None,
        }
    }

    pub(super) fn view(self) -> Option<SessionView> {
        match self {
            Self::Overview => Some(SessionView::Overview),
            Self::Prompts => None,
            Self::Changes => Some(SessionView::Changes),
            Self::Activity => Some(SessionView::Activity),
            Self::Usage => Some(SessionView::Usage),
            Self::Details => Some(SessionView::Details),
            Self::Mcp => Some(SessionView::Mcp),
            Self::Tools => Some(SessionView::Tools),
            Self::Permissions => Some(SessionView::Permissions),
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
            .map(|index| index as isize)
            .unwrap_or(if direction > 0 { -1 } else { 0 });
        let next = (index + direction).rem_euclid(Self::ORDER.len() as isize);
        Self::ORDER[next as usize]
    }
}

pub(super) struct Presentation<'a> {
    pub labels: &'a command_center::CatalogLabels,
    pub pending: bool,
    pub message: Option<&'a str>,
    pub archive: bool,
    pub collision: bool,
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
        archive,
        collision,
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
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(3),
    ])
    .areas(area);

    draw_header(frame, head, session, labels, archive, collision);
    draw_tabs(frame, tabs, tab, Some(pointer));

    let ui = &page.ui;
    let failure_hint = if ui.selected_work_log_failure().is_some() {
        " · N failure evidence"
    } else {
        ""
    };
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
        let visible = ui.evidence_visible();
        if let Some(inspection) = &ui.evidence_inspection {
            table.draw_expanded_filtered(frame, body, visible, ui.scroll, inspection);
        } else if table.is_work_log()
            && body.width < 96
            && body.height < 18
            && !table.show_references
        {
            table.draw_list_filtered(frame, body, visible, ui.scroll);
        } else {
            table.draw_with_inspector_filtered(frame, body, visible, ui.scroll, true);
        }
        if table.is_work_log() && ui.evidence_inspection.is_none() {
            let has_command = page
                .operation_details
                .iter()
                .any(|entry| entry.kind == crate::OperationDetailKind::Command);
            let refs = if ui.selected_evidence_has_references() {
                " · # refs"
            } else {
                ""
            };
            let command = if has_command { " · C command" } else { "" };
            Some(format!(
                "↑↓ select · Enter detail · / filter · f kind{command}{refs} · W worker{failure_hint} · Esc back"
            ))
        } else if ui.evidence_inspection.is_some() {
            let refs = if ui.selected_evidence_has_references() {
                " · # refs"
            } else {
                ""
            };
            Some(format!("↑↓ scroll{refs}{failure_hint} · Esc back"))
        } else {
            let refs = if ui.selected_evidence_has_references() {
                " · # refs"
            } else {
                ""
            };
            Some(format!(
                "↑↓ select · Enter inspect · / filter{refs} · Esc back"
            ))
        }
    } else {
        crate::render_selected_pane_untitled(frame, ui, body);
        match tab {
            Tab::Details if page.session_references.is_some() => Some(
                if page.showing_session_references {
                    "# summary · ↑↓ scroll · Esc back"
                } else {
                    "# technical references · ↑↓ scroll · Esc back"
                }
                .into(),
            ),
            Tab::Overview => Some(overview_content_hint(ui, body, session.reviewed)),
            _ => None,
        }
    };

    let filter = ui
        .selected_evidence_id()
        .and_then(|id| ui.evidence_filter.get(&id));
    let filter_field = filter.and_then(|filter| {
        let label = if ui.activity_requests_only() {
            "Agent requests only · Filter page:"
        } else {
            "Filter page:"
        };
        filter.field(label, footer.width)
    });
    let filter_keys = filter.and_then(|filter| filter.keys());
    let content = content_hint
        .as_deref()
        .unwrap_or("↑↓ read · Esc back · P prompts · ? help");
    let hints = format!("Tab/←→ sections · {content}");
    let mut footer_lines = Vec::new();
    if let Some(field) = filter_field {
        footer_lines.push(field);
    } else if let Some(error) = message {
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
    let keys = if let Some(filter_keys) = filter_keys {
        format!("{pages}{filter_keys}")
    } else {
        format!("{pages}{hints}")
    };
    // Build the styled legend without silently dropping shortcuts on narrow
    // terminals; the wrapping footer paragraph breaks it at word boundaries
    // within the three reserved rows.
    let legend_width = footer
        .width
        .max(u16::try_from(keys.chars().count()).unwrap_or(u16::MAX))
        .max(1);
    let legend_area = Rect::new(footer.x, footer.y, legend_width, 1);
    footer_lines.push(crate::components::legend(&keys, legend_area));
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
        archive,
        collision,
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
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(3),
    ])
    .areas(area);
    draw_header(frame, head, session, labels, archive, collision);
    navigator.set_layout(area.width);
    let browsing = navigator.section_navigation_available();
    draw_tabs(frame, tabs, Tab::Prompts, browsing.then_some(pointer));
    navigator.draw(frame, body);
    let mut lines = Vec::new();
    if let Some(error) = message {
        lines.push(Line::styled(visible_text(error), label_style()));
    }
    let _ = pending;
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
    archive: bool,
    collision: bool,
) {
    let name = labels.session_name(session);
    let project = session
        .project_origin
        .is_some()
        .then(|| project_label(session));
    let provider = session.provider_label();
    let age_text = age(session.updated_at_unix_ns);
    let updated = (session.updated_at_unix_ns != 0)
        .then(|| crate::time_format::clock(session.updated_at_unix_ns))
        .map(|clock| clock.get(..5).unwrap_or(clock.as_str()).to_owned());
    let header = crate::components::RecordHeader {
        title: &name,
        project: project.as_deref(),
        state: session.state.as_deref(),
        age: (age_text != "—").then_some(age_text.as_str()),
        runtime: Some(provider),
        collision,
        worker: session.worker_id.is_some(),
        updated: updated.as_deref(),
        archive,
    };
    let lines = crate::components::record_header_lines(&header, head.width)
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            if index == 0 {
                line.style(theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD))
            } else {
                line.style(label_style())
            }
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(theme::foreground(theme::palette().border_subtle)),
        ),
        head,
    );
}

pub(super) fn draw_tabs(
    frame: &mut Frame,
    area: Rect,
    current: Tab,
    mut pointer: Option<&mut Pointer>,
) {
    let full = area.width >= 58;
    let mut x = area.x;
    let mut line = Vec::new();
    for (tab, compact) in Tab::ORDER
        .into_iter()
        .zip(["Over", "Prompts", "Changes", "Act", "Usage"])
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

/// Actual destination named by the single Overview contextual action row, taken
/// from the pane itself so a missing/stale target never advertises a dead key.
fn overview_action_destination(ui: &crate::UiModel) -> Option<&str> {
    let pane = ui
        .panes
        .iter()
        .find(|pane| pane.title == "Session overview")?;
    let value = pane
        .rows
        .iter()
        .find(|row| row.label == "Action" && row.value.starts_with("Enter"))?
        .value
        .as_str();
    let rest = value.strip_prefix("Enter")?.trim_start();
    let rest = rest.strip_prefix('·').unwrap_or(rest).trim_start();
    (!rest.is_empty()).then_some(rest)
}

/// Footer affordance for the single Overview contextual action.
fn overview_action_available(ui: &crate::UiModel) -> bool {
    overview_action_destination(ui).is_some()
}

/// Whether the Action row is currently inside the visible Overview body. When
/// it is visible the footer omits its Enter hint so the pane and footer do not
/// duplicate the same instruction.
fn overview_action_visible(ui: &crate::UiModel, body: Rect) -> bool {
    if from_overview_body_metrics(ui, body).is_none() {
        return false;
    }
    let Some(pane) = ui
        .panes
        .iter()
        .find(|pane| pane.title == "Session overview")
    else {
        return false;
    };
    let inner_width = body.width.saturating_sub(2).max(1);
    let inner_height = usize::from(body.height.saturating_sub(2));
    if inner_height == 0 {
        return false;
    }
    let lines = crate::pane_lines(pane, inner_width, &ui.overview_prefix);
    let Some(action_line) = lines
        .iter()
        .position(|line| line.label_end.is_some() && line.text.starts_with("Action"))
    else {
        return false;
    };
    action_line >= ui.scroll && action_line < ui.scroll.saturating_add(inner_height)
}

fn from_overview_body_metrics(ui: &crate::UiModel, body: Rect) -> Option<()> {
    overview_action_destination(ui)?;
    (body.width >= 2 && body.height > 2).then_some(())
}

fn overview_content_hint(ui: &crate::UiModel, body: Rect, reviewed: bool) -> String {
    let mut parts = Vec::new();
    if overview_action_available(ui)
        && !overview_action_visible(ui, body)
        && let Some(destination) = overview_action_destination(ui)
    {
        parts.push(format!("Enter {destination}"));
    }
    if ui.overview_reply_available() {
        parts.push("r read agent reply".to_owned());
    }
    if !reviewed {
        parts.push("Space mark reviewed".to_owned());
    }
    parts.push(
        "P prompts · s work log · c changes · Ctrl+R review · u usage · t traces · Esc back"
            .to_owned(),
    );
    parts.join(" · ")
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

    fn session() -> RecordedSession {
        use super::super::{HomeEvidence, ProjectOrigin, ReviewVersion};

        RecordedSession {
            harness_id: "harness.codex".into(),
            provider_display_name: None,
            session_id: "opaque-session-id".into(),
            worker_id: Some("worker-123".into()),
            task_title: Some(
                "A deliberately long task title that would hide the session context".into(),
            ),
            native_context: None,
            project_path: Some("/home/user/projects/agenturm".into()),
            project_origin: Some(ProjectOrigin::NativeRecordedWorkspace),
            updated_at_unix_ns: 0,
            snapshot_id: 42.into(),
            state: Some("waiting".into()),
            reason: None,
            turn_id: None,
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: ReviewVersion {
                receipt_sequence: 1,
                retained_observations: 1,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        }
    }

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
            let expected = ["Over", "Prompts", "Changes", "Act", "Usage"]
                [Tab::ORDER.iter().position(|t| *t == tab).unwrap()];
            assert_eq!(label.trim_start_matches('>'), expected);
        }
    }

    #[test]
    fn compact_inspector_keeps_session_state_visible_below_a_long_title() {
        let session = session();
        let mut labels = command_center::CatalogLabels::default();
        labels.update(std::slice::from_ref(&session));
        let mut terminal = Terminal::new(TestBackend::new(60, 3)).unwrap();

        terminal
            .draw(|frame| draw_header(frame, frame.area(), &session, &labels, false, false))
            .unwrap();

        let buffer = terminal.backend().buffer();
        let text: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("waiting"), "{text}");
        assert!(text.contains("Codex"), "{text}");
        assert!(text.contains("agenturm"), "{text}");
        assert!(!text.contains("Recorded state:"), "{text}");
        assert!(!text.contains("worker-123"), "{text}");
    }

    #[test]
    fn overview_action_footer_affordance_only_exists_with_an_action_row() {
        use agenturm_kernel::{ExtensionId, MetricRow, PaneModel, Snapshot};
        let overview = ExtensionId::parse("app.session-overview").unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.panes.insert(
            overview.clone(),
            PaneModel {
                title: "Session overview".into(),
                rows: vec![
                    MetricRow {
                        label: "Failed operation".into(),
                        value: "An earlier operation failed. Recovery unknown.".into(),
                    },
                    MetricRow {
                        label: "Next action".into(),
                        value: "Inspect the failed operation and its cause.".into(),
                    },
                ],
            },
        );
        let without = crate::UiModel::from_snapshot(snapshot.clone());
        assert!(!overview_action_available(&without));
        snapshot
            .panes
            .get_mut(&overview)
            .unwrap()
            .rows
            .push(MetricRow {
                label: "Action".into(),
                value: "Enter · Open Work log · failed operation".into(),
            });
        let with = crate::UiModel::from_snapshot(snapshot);
        assert!(overview_action_available(&with));
        assert_eq!(
            overview_action_destination(&with),
            Some("Open Work log · failed operation")
        );
    }

    #[test]
    fn overview_footer_omits_duplicate_enter_and_preserves_named_destination_and_hints() {
        use agenturm_kernel::{ExtensionId, MetricRow, PaneModel, Snapshot};
        let overview = ExtensionId::parse("app.session-overview").unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.panes.insert(
            overview,
            PaneModel {
                title: "Session overview".into(),
                rows: vec![
                    MetricRow {
                        label: "Failed operation".into(),
                        value: "cargo test failed".into(),
                    },
                    MetricRow {
                        label: "Action".into(),
                        value: "Enter · Open Work log · failed operation".into(),
                    },
                ],
            },
        );
        let mut model = crate::UiModel::from_snapshot(snapshot);
        model.set_overview_conversation(Vec::new(), true);
        // Visible Action row: footer does not repeat the Enter instruction.
        let visible = overview_content_hint(&model, Rect::new(0, 0, 80, 24), false);
        assert!(!visible.contains("Enter "), "{visible}");
        assert!(!visible.contains("exact evidence"), "{visible}");
        assert!(visible.contains("r read agent reply"), "{visible}");
        for expected in [
            "P prompts",
            "s work log",
            "Ctrl+R review",
            "u usage",
            "t traces",
            "Esc back",
        ] {
            assert!(visible.contains(expected), "missing {expected}: {visible}");
        }
        // Scrolled past the Action row: footer advertises the actual key and
        // destination from the pane rather than a hardcoded generic phrase.
        model.scroll = 5;
        let scrolled = overview_content_hint(&model, Rect::new(0, 0, 80, 24), false);
        assert!(
            scrolled.contains("Enter Open Work log · failed operation"),
            "{scrolled}"
        );
        assert!(scrolled.contains("r read agent reply"), "{scrolled}");
        assert!(!scrolled.contains("exact evidence"), "{scrolled}");
        for (width, height) in [(60u16, 18u16), (80, 24), (120, 36)] {
            let hint = overview_content_hint(&model, Rect::new(0, 0, width, height), false);
            assert!(hint.contains("Enter Open Work log · failed operation"));
            assert!(hint.contains("Esc back"));
        }
    }

    #[test]
    fn overview_inspector_renders_action_destination_without_duplicate_enter_at_review_sizes() {
        use agenturm_kernel::{ExtensionId, MetricRow};
        for (width, height) in [(60u16, 18u16), (80, 24), (120, 36)] {
            let mut row = super::super::tests::session(
                "harness.opencode.review",
                "ses-review",
                "completed",
                None,
            );
            row.task_title = Some("Refund review".into());
            let mut page = super::super::tests::session_history_page(&["Session overview"]);
            let overview = ExtensionId::parse("app.session-0").unwrap();
            page.snapshot.panes.get_mut(&overview).unwrap().rows = vec![
                MetricRow {
                    label: "Failed operation".into(),
                    value: "cargo test failed".into(),
                },
                MetricRow {
                    label: "You asked".into(),
                    value: "Check refund handling for duplicate payments".into(),
                },
                MetricRow {
                    label: "Agent reported".into(),
                    value: "The refund flag was fixed after retrying.".into(),
                },
                MetricRow {
                    label: "Action".into(),
                    value: "Enter · Open Work log · failed operation".into(),
                },
            ];
            let mut view = super::super::HistoryView::new(
                super::super::HistorySelection::Session(
                    row.clone(),
                    super::super::SessionView::Overview,
                ),
                page,
            );
            view.page.ui.set_overview_conversation(Vec::new(), true);
            let mut workspace = super::super::Workspace::new();
            workspace
                .agents
                .update(super::super::tests::catalog(vec![row]));
            workspace.history.push(view);
            let rendered = super::super::tests::workspace_text(&mut workspace, width, height);
            assert!(
                rendered.contains("Open Work log · failed operation"),
                "{width}x{height}:\n{rendered}"
            );
            assert!(
                !rendered.contains("exact evidence"),
                "{width}x{height}:\n{rendered}"
            );
            assert!(
                !rendered.contains("Enter open"),
                "{width}x{height}:\n{rendered}"
            );
            assert!(
                rendered.contains("r read agent reply"),
                "{width}x{height}:\n{rendered}"
            );
            assert!(
                rendered.contains("s work log"),
                "{width}x{height}:\n{rendered}"
            );
            assert!(
                rendered.contains("Refund flag") || rendered.contains("refund flag"),
                "{width}x{height}:\n{rendered}"
            );
        }
    }

    #[test]
    fn colliding_untitled_same_project_runs_are_distinct_at_sixty_columns() {
        let mut first = session();
        first.task_title = None;
        first.native_context = None;
        first.state = Some("working".into());
        first.worker_id = None;
        first.updated_at_unix_ns = 1_800_000_000_000_000_000;
        let mut second = first.clone();
        second.harness_id = "harness.pi".into();
        second.state = Some("completed".into());
        second.updated_at_unix_ns = 1_800_000_060_000_000_000;
        let mut labels = command_center::CatalogLabels::default();
        labels.update(&[first.clone(), second.clone()]);
        let render = |session: &RecordedSession| {
            let mut terminal = Terminal::new(TestBackend::new(60, 3)).unwrap();
            terminal
                .draw(|frame| draw_header(frame, frame.area(), session, &labels, false, true))
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        let left = render(&first);
        let right = render(&second);
        assert_ne!(left, right);
        assert!(
            left.contains("payments") || left.contains("agenturm"),
            "{left}"
        );
        assert!(!left.contains("opaque-session-id"), "{left}");
        assert!(!right.contains("opaque-session-id"), "{right}");
    }
}
