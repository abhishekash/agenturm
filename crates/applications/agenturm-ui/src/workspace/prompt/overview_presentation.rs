//! Compact Overview presentation for one run.
//!
//! This module is presentation-only: contributors supply typed strings and
//! disclosure status, and it composes plain labels and bounded reading order.
//! It never reads a provider, a grant, or stored content. An authorized request
//! excerpt and separately authorized agent report are shown only when supplied;
//! a pending, denied, unavailable or unauthorized reply contributes a status
//! with no body. Observed work leads with a pending decision or failure.

use crate::theme;
use crate::visible_text;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ObservedWorkKind {
    PendingDecision,
    Failure,
    Activity,
    Other,
}

impl ObservedWorkKind {
    fn rank(self) -> u8 {
        match self {
            Self::PendingDecision => 0,
            Self::Failure => 1,
            Self::Activity => 2,
            Self::Other => 3,
        }
    }

    fn leads(self) -> bool {
        matches!(self, Self::PendingDecision | Self::Failure)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObservedWorkRow {
    pub kind: ObservedWorkKind,
    pub label: String,
    pub value: String,
}

impl ObservedWorkRow {
    pub(crate) fn new(
        kind: ObservedWorkKind,
        label: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            label: label.into(),
            value: value.into(),
        }
    }
}

/// Disclosure state for the selected visible reply. Only `Available` carries
/// text; every other state is a fixed status and can never leak a body.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum AgentReplyState {
    #[default]
    NotAuthorized,
    Pending,
    Denied,
    Unavailable,
    Available {
        text: String,
    },
}

impl AgentReplyState {
    pub(crate) fn available(text: impl Into<String>) -> Self {
        Self::Available { text: text.into() }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CompactOverviewInput {
    /// Only populated after request disclosure is authorized.
    pub request_excerpt: Option<String>,
    /// Shown only when distinct from the authorized request excerpt.
    pub latest_instruction: Option<String>,
    pub agent_reply: AgentReplyState,
    pub observed_work: Vec<ObservedWorkRow>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OverviewSection {
    ObservedWork,
    Request,
    LatestInstruction,
    AgentReport,
    AgentStatus,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompactOverviewRow {
    pub section: OverviewSection,
    pub label: String,
    pub value: String,
}

/// One already-wrapped line ready for the titleless Overview block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OverviewLine {
    pub text: String,
    pub label_end: Option<usize>,
    pub heading: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompactOverview {
    rows: Vec<CompactOverviewRow>,
}

fn inline_text(text: &str) -> Option<String> {
    let joined = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!joined.is_empty()).then(|| visible_text(&joined))
}

fn report_text(text: &str) -> Option<String> {
    let mut lines = text
        .split('\n')
        .map(|line| visible_text(line.trim_end_matches('\r')))
        .collect::<Vec<_>>();
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

impl CompactOverview {
    pub(crate) fn from_inputs(input: CompactOverviewInput) -> Self {
        let request = input.request_excerpt.as_deref().and_then(inline_text);
        let latest = input
            .latest_instruction
            .as_deref()
            .and_then(inline_text)
            .filter(|latest| Some(latest) != request.as_ref());

        let mut observed = input
            .observed_work
            .into_iter()
            .filter_map(|row| {
                let value = inline_text(&row.value)?;
                let label = inline_text(&row.label).unwrap_or_default();
                Some(ObservedWorkRow {
                    kind: row.kind,
                    label,
                    value,
                })
            })
            .collect::<Vec<_>>();
        observed.sort_by_key(|row| row.kind.rank());
        let (leads, rest) = observed
            .into_iter()
            .partition::<Vec<_>, _>(|row| row.kind.leads());

        let mut rows = Vec::new();
        for row in leads {
            rows.push(CompactOverviewRow {
                section: OverviewSection::ObservedWork,
                label: row.label,
                value: row.value,
            });
        }
        if let Some(request) = request {
            rows.push(CompactOverviewRow {
                section: OverviewSection::Request,
                label: "You asked".into(),
                value: request,
            });
        }
        if let Some(latest) = latest {
            rows.push(CompactOverviewRow {
                section: OverviewSection::LatestInstruction,
                label: "Latest instruction".into(),
                value: latest,
            });
        }
        match input.agent_reply {
            AgentReplyState::Available { text } => {
                if let Some(text) = report_text(&text) {
                    rows.push(CompactOverviewRow {
                        section: OverviewSection::AgentReport,
                        label: "Agent reported".into(),
                        value: text,
                    });
                }
            }
            AgentReplyState::NotAuthorized => rows.push(CompactOverviewRow {
                section: OverviewSection::AgentStatus,
                label: "Agent reply".into(),
                value: "Not shared for this run".into(),
            }),
            AgentReplyState::Pending => rows.push(CompactOverviewRow {
                section: OverviewSection::AgentStatus,
                label: "Agent reply".into(),
                value: "No reply yet for this turn".into(),
            }),
            AgentReplyState::Denied => rows.push(CompactOverviewRow {
                section: OverviewSection::AgentStatus,
                label: "Agent reply".into(),
                value: "Not authorized to read this reply".into(),
            }),
            AgentReplyState::Unavailable => rows.push(CompactOverviewRow {
                section: OverviewSection::AgentStatus,
                label: "Agent reply".into(),
                value: "Reply unavailable from this source".into(),
            }),
        }
        for row in rest {
            rows.push(CompactOverviewRow {
                section: OverviewSection::ObservedWork,
                label: row.label,
                value: row.value,
            });
        }
        Self { rows }
    }

    pub(crate) fn rows(&self) -> &[CompactOverviewRow] {
        &self.rows
    }

    /// Wrap every row once for the available reading width. Field rows keep a
    /// muted label inline; the agent report is a named section whose wrapped
    /// body is indented, making it the largest readable block without a title.
    pub(crate) fn wrapped_lines(&self, width: usize) -> Vec<OverviewLine> {
        let width = width.max(1);
        let mut lines = Vec::new();
        if self.rows.is_empty() {
            lines.push(OverviewLine {
                text: "No request, reply, or recorded activity is available for this run.".into(),
                label_end: None,
                heading: false,
            });
            return lines;
        }
        for row in &self.rows {
            match row.section {
                OverviewSection::AgentReport => {
                    for heading in super::wrap_line(&row.label, width) {
                        lines.push(OverviewLine {
                            text: heading,
                            label_end: None,
                            heading: true,
                        });
                    }
                    let indent = if width > 2 { "  " } else { "" };
                    let body_width = width.saturating_sub(indent.len()).max(1);
                    for source_line in row.value.split('\n') {
                        if source_line.trim().is_empty() {
                            lines.push(OverviewLine {
                                text: String::new(),
                                label_end: None,
                                heading: false,
                            });
                            continue;
                        }
                        for wrapped in super::wrap_line(source_line, body_width) {
                            lines.push(OverviewLine {
                                text: if wrapped.is_empty() {
                                    String::new()
                                } else {
                                    format!("{indent}{wrapped}")
                                },
                                label_end: None,
                                heading: false,
                            });
                        }
                    }
                }
                _ => {
                    if row.label.is_empty() {
                        for wrapped in super::wrap_line(&row.value, width) {
                            lines.push(OverviewLine {
                                text: wrapped,
                                label_end: None,
                                heading: false,
                            });
                        }
                        continue;
                    }
                    let combined = format!("{}  {}", row.label, row.value);
                    for (index, wrapped) in
                        super::wrap_line(&combined, width).into_iter().enumerate()
                    {
                        let label_end = (index == 0 && wrapped.starts_with(&row.label))
                            .then_some(row.label.len());
                        lines.push(OverviewLine {
                            text: wrapped,
                            label_end,
                            heading: false,
                        });
                    }
                }
            }
        }
        lines
    }

    /// Draw the compact Overview with its title hidden. Callers supply the
    /// existing pane scroll offset; no pagination or search controls exist.
    pub(crate) fn draw(&self, frame: &mut Frame, area: Rect, scroll: usize) {
        let block = Block::default()
            .borders(Borders::TOP)
            .padding(Padding::new(1, 1, 0, 1))
            .border_style(theme::foreground(theme::palette().border_subtle))
            .style(crate::surface(theme::palette().surface));
        let inner = block.inner(area);
        if inner.width == 0 || inner.height == 0 {
            frame.render_widget(block, area);
            return;
        }
        let width = usize::from(inner.width);
        let lines = self.wrapped_lines(width);
        let visible = lines
            .iter()
            .skip(scroll)
            .take(usize::from(inner.height))
            .map(|line| {
                if line.heading {
                    Line::styled(
                        line.text.as_str(),
                        theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD),
                    )
                } else if let Some(end) = line.label_end {
                    let (label, value) = line.text.split_at(end);
                    Line::from(vec![
                        Span::styled(label, crate::label_style()),
                        Span::raw(value),
                    ])
                } else {
                    Line::from(line.text.as_str())
                }
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(visible).block(block), area);
    }

    pub(crate) fn line_count(&self, width: u16) -> usize {
        let width = usize::from(width).saturating_sub(2).max(1);
        self.wrapped_lines(width).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::CellWidth;

    fn render(overview: &CompactOverview, width: u16, height: u16, scroll: usize) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let buffer = terminal
            .draw(|frame| overview.draw(frame, frame.area(), scroll))
            .unwrap()
            .buffer;
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn no_generic_advice(framed: &str) {
        let lower = framed.to_lowercase();
        for forbidden in [
            "no tests",
            "no checks",
            "missing check",
            "missing test",
            "consider adding",
            "verification",
            "next page",
            "older page",
            "pagination",
            "load more",
            "session overview",
        ] {
            assert!(
                !lower.contains(forbidden),
                "generic or hidden-title copy {forbidden:?} appeared in:\n{framed}"
            );
        }
    }

    #[test]
    fn sparse_no_check_review_shows_request_report_and_named_work_without_empty_headings() {
        let overview = CompactOverview::from_inputs(CompactOverviewInput {
            request_excerpt: Some("Summarize how the parser handles incremental input".into()),
            latest_instruction: None,
            agent_reply: AgentReplyState::available(
                "The parser buffers partial tokens, keeps the last complete frame and reports the stream as incomplete until the closing delimiter arrives.",
            ),
            observed_work: vec![
                ObservedWorkRow::new(ObservedWorkKind::Activity, "Read", "src/parser.rs"),
                ObservedWorkRow::new(ObservedWorkKind::Other, "Edited", "src/parser.rs"),
                ObservedWorkRow::new(ObservedWorkKind::Other, "Checks", "  "),
                ObservedWorkRow::new(ObservedWorkKind::Other, "Empty heading", "\n"),
            ],
        });
        let framed = render(&overview, 80, 24, 0);
        assert!(framed.contains("You asked"), "{framed}");
        assert!(framed.contains("Summarize how the parser handles incremental input"));
        assert!(framed.contains("Agent reported"), "{framed}");
        assert!(framed.contains("The parser buffers partial tokens"));
        assert!(framed.contains("Read") && framed.contains("src/parser.rs"));
        assert!(framed.contains("Edited"));
        assert!(!framed.contains("Latest instruction"), "{framed}");
        assert!(!framed.contains("Checks"), "{framed}");
        assert!(!framed.contains("Empty heading"), "{framed}");
        no_generic_advice(&framed);

        // A latest instruction identical to the request excerpt is not repeated.
        let same = CompactOverview::from_inputs(CompactOverviewInput {
            request_excerpt: Some("Run the focused parser tests".into()),
            latest_instruction: Some("Run the focused parser tests".into()),
            agent_reply: AgentReplyState::Pending,
            observed_work: Vec::new(),
        });
        let framed = render(&same, 80, 24, 0);
        assert!(!framed.contains("Latest instruction"), "{framed}");
        assert!(framed.contains("Run the focused parser tests"));
    }

    #[test]
    fn pending_third_turn_shows_no_previous_agent_reply() {
        let overview = CompactOverview::from_inputs(CompactOverviewInput {
            request_excerpt: Some("Third question after two completed turns".into()),
            latest_instruction: Some("Use the narrower parser case".into()),
            agent_reply: AgentReplyState::Pending,
            observed_work: vec![ObservedWorkRow::new(
                ObservedWorkKind::Activity,
                "Edited",
                "src/parser.rs",
            )],
        });
        let framed = render(&overview, 80, 24, 0);
        assert!(framed.contains("Third question after two completed turns"));
        assert!(framed.contains("Latest instruction"), "{framed}");
        assert!(framed.contains("Use the narrower parser case"));
        assert!(framed.contains("No reply yet for this turn"), "{framed}");
        assert!(!framed.contains("Agent reported"), "{framed}");
        assert!(!framed.contains("OLD_REPLY_SENTINEL"), "{framed}");
        let rows = overview.rows();
        assert!(
            rows.iter()
                .all(|row| row.section != OverviewSection::AgentReport)
        );
        assert!(
            rows.iter()
                .any(|row| row.label == "Agent reply" && row.value == "No reply yet for this turn")
        );
    }

    #[test]
    fn denied_unavailable_and_unauthorized_replies_carry_no_private_body() {
        for (state, expected) in [
            (AgentReplyState::Denied, "Not authorized to read this reply"),
            (
                AgentReplyState::Unavailable,
                "Reply unavailable from this source",
            ),
            (AgentReplyState::NotAuthorized, "Not shared for this run"),
        ] {
            let overview = CompactOverview::from_inputs(CompactOverviewInput {
                request_excerpt: Some("Explain the failed deployment".into()),
                latest_instruction: None,
                agent_reply: state,
                observed_work: vec![ObservedWorkRow::new(
                    ObservedWorkKind::Failure,
                    "Failed command",
                    "deploy exited 2",
                )],
            });
            let framed = render(&overview, 80, 24, 0);
            assert!(framed.contains("Agent reply"), "{framed}");
            assert!(framed.contains(expected), "{framed}");
            assert!(!framed.contains("Agent reported"), "{framed}");
            assert!(!framed.contains("PRIVATE_REPLY_SENTINEL"), "{framed}");
            let status_rows = overview
                .rows()
                .iter()
                .filter(|row| row.section == OverviewSection::AgentStatus)
                .collect::<Vec<_>>();
            assert_eq!(status_rows.len(), 1);
            assert_eq!(status_rows[0].value, expected);
            assert!(
                overview
                    .rows()
                    .iter()
                    .all(|row| row.section != OverviewSection::AgentReport)
            );
        }
    }

    #[test]
    fn long_unicode_reply_wraps_within_width_and_is_the_largest_section() {
        let long_reply = format!(
            "Unicode reply 界 e\u{301} café 🚀 {}\n\nSecond paragraph ends with REPORT_TAIL_MARKER.",
            "wrapped words without loss ".repeat(10)
        );
        let overview = CompactOverview::from_inputs(CompactOverviewInput {
            request_excerpt: Some("What changed?".into()),
            latest_instruction: None,
            agent_reply: AgentReplyState::available(long_reply.clone()),
            observed_work: vec![ObservedWorkRow::new(
                ObservedWorkKind::Activity,
                "Edited",
                "src/lib.rs",
            )],
        });
        for (width, height) in [(60u16, 36u16), (80, 30), (120, 36)] {
            let inner = usize::from(width - 2);
            let wrapped = overview.wrapped_lines(inner);
            for line in &wrapped {
                assert!(
                    usize::from(line.text.as_str().cell_width()) <= inner,
                    "line exceeds width {inner}: {:?}",
                    line.text
                );
            }
            let heading = wrapped
                .iter()
                .position(|line| line.heading && line.text == "Agent reported")
                .expect("report heading");
            let body = wrapped[heading + 1..]
                .iter()
                .take_while(|line| line.label_end.is_none() && !line.heading)
                .count();
            assert!(body >= 3, "report is the largest section at width {width}");
            let framed = render(&overview, width, height, 0);
            assert!(framed.contains("Agent reported"));
            assert!(framed.contains("Unicode reply"));
            assert!(framed.contains("界") && framed.contains("café") && framed.contains("🚀"));
            assert!(framed.contains("REPORT_TAIL_MARKER"), "{framed}");
            assert!(framed.contains("Second paragraph"), "{framed}");
            assert!(framed.contains("Edited") && framed.contains("src/lib.rs"));
            no_generic_advice(&framed);
        }
        assert!(
            overview.line_count(60) > overview.line_count(120),
            "narrow width wraps the long reply more than wide width"
        );
    }

    #[test]
    fn pending_decision_or_failure_leads_before_other_work_and_agent_claims() {
        let overview = CompactOverview::from_inputs(CompactOverviewInput {
            request_excerpt: Some("Fix the build".into()),
            latest_instruction: None,
            agent_reply: AgentReplyState::available("Everything passes; all checks passed."),
            observed_work: vec![
                ObservedWorkRow::new(ObservedWorkKind::Activity, "Read", "Cargo.toml"),
                ObservedWorkRow::new(
                    ObservedWorkKind::Failure,
                    "Failed command",
                    "cargo test exited 101",
                ),
                ObservedWorkRow::new(ObservedWorkKind::Activity, "Edited", "src/main.rs"),
                ObservedWorkRow::new(
                    ObservedWorkKind::PendingDecision,
                    "Pending decision",
                    "Approve deployment?",
                ),
            ],
        });
        let framed = render(&overview, 80, 24, 0);
        let position = |needle: &str| {
            framed
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{framed}"))
        };
        assert!(position("Approve deployment?") < position("cargo test exited 101"));
        assert!(position("cargo test exited 101") < position("You asked"));
        assert!(position("cargo test exited 101") < position("Agent reported"));
        assert!(position("Agent reported") < position("Everything passes; all checks passed."));
        assert!(position("Agent reported") < position("Read"));
        assert!(position("Read") < position("Edited"));
        let rows = overview.rows();
        assert_eq!(rows[0].value, "Approve deployment?");
        assert_eq!(rows[1].value, "cargo test exited 101");
        assert_eq!(rows[2].section, OverviewSection::Request);
        assert_eq!(rows[3].section, OverviewSection::AgentReport);
    }
}
