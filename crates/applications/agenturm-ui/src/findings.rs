//! Page-local findings and exact retained occurrence browsing.

use super::pane_filter::{self, Filter, FilterKey};
use super::{
    MIN_HEIGHT, MIN_WIDTH, heading_style, label_style, panel, selection_style, theme, visible_text,
    wrap_display_width,
};
use crate::time_format;
use crate::workspace::command_center::CatalogLabels;
use agenturm_kernel::retained_history::RetainedFindingMode;
use agenturm_kernel::{
    ExtensionId, MetricRow, ObservationIdentity, ObservationPosition, ObservationScope,
    ReadSnapshot,
};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Cell, Paragraph, Row, Table, TableState, Wrap},
};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingsPage {
    pub groups: Vec<FindingGroup>,
    pub snapshot_id: ReadSnapshot,
    pub scanned: usize,
    pub has_older: bool,
    pub evaluation_partial: bool,
    pub retained_mode: RetainedFindingMode,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingGroup {
    pub source_id: ExtensionId,
    pub kind: &'static str,
    pub severity: String,
    pub signal: String,
    pub occurrences: Vec<FindingOccurrence>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingOccurrence {
    pub position: ObservationPosition,
    pub identity: ObservationIdentity,
    /// A current evaluation refers to a trace, not to an inferred span owner.
    /// Its position identifies the retained trace support used to select it.
    pub evaluation: Option<FindingEvaluation>,
    pub details: Vec<MetricRow>,
    /// Other recorded signals for this exact operation, never a reveal selector.
    pub related_signals: Vec<(String, ObservationPosition)>,
    /// A body-free selector for the existing protected source viewer.
    pub source: Option<FindingSource>,
    /// Reader-established capture/reveal availability for this occurrence.
    pub availability: FindingAvailability,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingEvaluation {
    pub trace_id: String,
    pub revision: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FindingSource {
    Command(String),
    CompanionCommand {
        reference: String,
        position: ObservationPosition,
    },
    Telemetry(Box<crate::TelemetrySpanEntry>),
    Log(Box<crate::TelemetryLogEntry>),
    Evaluation(Box<crate::EvaluationDetailEntry>),
}

/// Why a finding can or cannot offer the existing private source route.
///
/// The app sets a specific state only from its typed evidence/projection
/// contract. `Unavailable` is the truthful fallback when no specific reason is
/// established; the UI never infers capture from a missing route.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FindingAvailability {
    /// An actionable source selector is present and passes exact pinning.
    Available,
    /// Only recorded metadata exists for this typed evidence or metadata-only reader.
    RecordedMetadataOnly,
    /// A supported route exists, but this exact occurrence lacks captured source data.
    NotCaptured,
    /// No private source reader exists for this evidence.
    Unsupported,
    /// A route exists, but its source or history binding is unavailable.
    SourceUnavailable,
    /// A route exists, but current reader access does not permit it.
    PermissionRequired,
    /// No private source route is offered; no narrower reason is established.
    #[default]
    Unavailable,
}

impl FindingAvailability {
    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "Source route available",
            Self::RecordedMetadataOnly => "Recorded metadata only",
            Self::NotCaptured => "Not captured",
            Self::Unsupported => "Unsupported for this evidence",
            Self::SourceUnavailable => "Source unavailable",
            Self::PermissionRequired => "Permission required",
            Self::Unavailable => "Unavailable for this occurrence",
        }
    }
}

/// Shared notice when a content grant or permission blocks an existing source route.
pub const FINDING_PERMISSION_REQUIRED: &str = "Permission required for this finding source: it requires approval through the existing content grant controls";

impl FindingOccurrence {
    pub(super) fn inspected_source(&self) -> Option<FindingSource> {
        if self.evaluation.is_some() && !matches!(self.source, Some(FindingSource::Evaluation(_))) {
            return None;
        }
        if let Some(FindingSource::CompanionCommand { position, .. }) = &self.source
            && (position.harness_id != self.position.harness_id
                || position.snapshot_id != self.position.snapshot_id
                || !self
                    .related_signals
                    .iter()
                    .any(|(_, related)| related == position))
        {
            return None;
        }
        if let Some(FindingSource::Telemetry(span)) = &self.source
            && (span.source_id.as_str() != self.position.harness_id
                || self.position.revision != 0
                || self.position.event_id != format!("otlp:{}:{}", span.trace_id, span.span_id)
                || span.snapshot_id != self.position.snapshot_id
                || Some(span.session_id.as_str()) != self.identity.session_id.as_deref()
                || span.worker_id != self.identity.worker_id
                || span.turn_id != self.identity.turn_id)
        {
            return None;
        }
        if let Some(FindingSource::Log(log)) = &self.source
            && (log.source_id.as_str() != self.position.harness_id
                || log.event_id != self.position.event_id
                || log.revision != self.position.revision
                || log.observed_at_unix_ns != self.position.observed_at_unix_ns
                || log.snapshot_id != self.position.snapshot_id
                || log.identity != self.identity)
        {
            return None;
        }
        if let Some(FindingSource::Evaluation(detail)) = &self.source
            && !self.evaluation.as_ref().is_some_and(|outcome| {
                detail.source.as_str() == self.position.harness_id
                    && outcome.trace_id == detail.trace_id
                    && outcome.revision == detail.revision
                    && detail.snapshot_id.incarnation() == self.position.snapshot_id.incarnation()
                    && detail.snapshot_id.watermark() >= self.position.snapshot_id.watermark()
            })
        {
            return None;
        }
        self.source.clone()
    }
}

#[derive(Clone, Copy)]
enum Level {
    Groups,
    Occurrences,
    Detail,
}

pub(super) struct Browser {
    page: FindingsPage,
    level: Level,
    group: TableState,
    visible: Vec<usize>,
    filter: Filter,
    filter_dirty: bool,
    exact_owner_terms: Vec<String>,
    fuzzy_terms: Option<pane_filter::Matcher>,
    visible_occurrences: Vec<usize>,
    show_other_occurrences: bool,
    occurrence: TableState,
    references: bool,
    scroll: usize,
    scroll_limit: usize,
    page_height: usize,
}

impl Browser {
    pub(super) fn new(page: FindingsPage) -> Self {
        let selection = (!page.groups.is_empty()).then_some(0);
        Self {
            visible: (0..page.groups.len()).collect(),
            filter: Filter::default(),
            filter_dirty: false,
            exact_owner_terms: Vec::new(),
            fuzzy_terms: None,
            visible_occurrences: Vec::new(),
            show_other_occurrences: false,
            page,
            level: Level::Groups,
            group: TableState::default().with_selected(selection),
            occurrence: TableState::default(),
            references: false,
            scroll: 0,
            scroll_limit: 0,
            page_height: 1,
        }
    }

    fn group(&self) -> Option<&FindingGroup> {
        self.page
            .groups
            .get(*self.visible.get(self.group.selected()?)?)
    }

    fn group_mut(&mut self) -> Option<&mut FindingGroup> {
        let index = *self.visible.get(self.group.selected()?)?;
        self.page.groups.get_mut(index)
    }

    /// Record an actual content-grant denial for the inspected occurrence.
    pub(super) fn mark_selected_permission_required(&mut self) {
        let Some(index) = self
            .occurrence
            .selected()
            .and_then(|selected| self.visible_occurrences.get(selected).copied())
        else {
            return;
        };
        if let Some(row) = self
            .group_mut()
            .and_then(|group| group.occurrences.get_mut(index))
        {
            row.availability = FindingAvailability::PermissionRequired;
        }
    }

    pub(super) fn inspected_occurrence(&self) -> Option<&FindingOccurrence> {
        if !matches!(self.level, Level::Detail) {
            return None;
        }
        self.selected_occurrence()
    }

    fn selected_occurrence(&self) -> Option<&FindingOccurrence> {
        let index = *self.visible_occurrences.get(self.occurrence.selected()?)?;
        self.group()?.occurrences.get(index)
    }

    pub(super) fn editing_filter(&self) -> bool {
        self.filter.editing()
    }

    pub(super) fn filter(&self) -> Filter {
        self.filter.committed()
    }

    pub(super) fn set_filter(&mut self, filter: Filter) {
        self.filter = filter;
        self.filter_dirty = true;
    }

    fn apply_filter(&mut self, labels: &CatalogLabels) {
        if !self.filter_dirty {
            return;
        }
        self.filter_dirty = false;
        // A whole token naming an owner on this page is an exact, case-insensitive
        // constraint. Other terms retain the pane's case-insensitive substring search.
        let owner_ids: BTreeSet<String> = self
            .page
            .groups
            .iter()
            .flat_map(|group| &group.occurrences)
            .flat_map(owner_ids)
            .map(str::to_lowercase)
            .collect();
        let mut exact_owner_terms = Vec::new();
        let mut fuzzy_terms = Vec::new();
        for term in self.filter.query().split_whitespace() {
            let lower = term.to_lowercase();
            if owner_ids.contains(&lower) {
                exact_owner_terms.push(lower);
            } else {
                fuzzy_terms.push(term);
            }
        }
        self.exact_owner_terms = exact_owner_terms;
        self.fuzzy_terms = Filter::with_query(fuzzy_terms.join(" ")).matcher();
        let previous = self
            .group
            .selected()
            .and_then(|index| self.visible.get(index).copied());
        self.visible = self
            .page
            .groups
            .iter()
            .enumerate()
            .filter_map(|(index, group)| {
                group
                    .occurrences
                    .iter()
                    .any(|row| self.matches_occurrence(group, row, labels))
                    .then_some(index)
            })
            .collect();
        self.group =
            TableState::default().with_selected(pane_filter::selection(&self.visible, previous));
    }

    fn matches_occurrence(
        &self,
        group: &FindingGroup,
        row: &FindingOccurrence,
        labels: &CatalogLabels,
    ) -> bool {
        if !self
            .exact_owner_terms
            .iter()
            .all(|term| owner_ids(row).any(|id| id.to_lowercase() == *term))
        {
            return false;
        }
        let Some(matcher) = &self.fuzzy_terms else {
            return true;
        };
        let (task, runtime) = owner(labels, row);
        matcher.matches(
            [
                group.kind,
                &group.signal,
                &group.severity,
                group.source_id.as_str(),
                task,
                runtime.as_ref(),
            ]
            .into_iter()
            .chain(owner_ids(row))
            .chain(
                row.evaluation
                    .as_ref()
                    .map(|outcome| outcome.trace_id.as_str()),
            )
            .chain(
                row.related_signals
                    .iter()
                    .map(|(signal, _)| signal.as_str()),
            ),
        )
    }

    fn map_occurrences(&mut self, labels: &CatalogLabels) {
        let previous = self
            .occurrence
            .selected()
            .and_then(|index| self.visible_occurrences.get(index).copied());
        self.visible_occurrences = self
            .group()
            .into_iter()
            .flat_map(|group| {
                group
                    .occurrences
                    .iter()
                    .enumerate()
                    .filter_map(|(index, row)| {
                        (self.show_other_occurrences || self.matches_occurrence(group, row, labels))
                            .then_some(index)
                    })
            })
            .collect();
        self.occurrence = TableState::default()
            .with_selected(pane_filter::selection(&self.visible_occurrences, previous));
    }

    fn has_hidden_occurrences(&self) -> bool {
        self.group()
            .is_some_and(|group| self.visible_occurrences.len() < group.occurrences.len())
    }

    pub(super) fn key(&mut self, code: KeyCode, labels: &CatalogLabels) -> bool {
        if matches!(self.level, Level::Groups) {
            match self.filter.key(code) {
                FilterKey::Changed => {
                    self.filter_dirty = true;
                    self.apply_filter(labels);
                    return true;
                }
                FilterKey::Handled => return true,
                FilterKey::Ignored => {}
            }
        }
        self.apply_filter(labels);
        if code == KeyCode::Enter {
            match self.level {
                Level::Groups
                    if self
                        .group()
                        .is_some_and(|group| !group.occurrences.is_empty()) =>
                {
                    self.show_other_occurrences = false;
                    self.visible_occurrences.clear();
                    self.map_occurrences(labels);
                    self.level = Level::Occurrences;
                }
                Level::Occurrences if self.selected_occurrence().is_some() => {
                    self.scroll = 0;
                    self.references = false;
                    self.level = Level::Detail;
                }
                _ => {}
            }
            return true;
        }
        if code == KeyCode::Esc {
            if matches!(self.level, Level::Detail) && self.references {
                self.references = false;
                self.scroll = 0;
                return true;
            }
            self.level = match self.level {
                Level::Groups => return false,
                Level::Occurrences => Level::Groups,
                Level::Detail => Level::Occurrences,
            };
            return true;
        }
        let page = self.page_height;
        match self.level {
            Level::Groups => move_cursor(&mut self.group, code, self.visible.len(), page),
            Level::Occurrences => {
                if code == KeyCode::Char('o')
                    && (self.show_other_occurrences || self.has_hidden_occurrences())
                {
                    self.show_other_occurrences = !self.show_other_occurrences;
                    self.map_occurrences(labels);
                    return true;
                }
                move_cursor(
                    &mut self.occurrence,
                    code,
                    self.visible_occurrences.len(),
                    page,
                )
            }
            Level::Detail => {
                if code == KeyCode::Char('#') {
                    self.references = !self.references;
                    self.scroll = 0;
                    return true;
                }
                let Some(scroll) = moved(code, self.scroll, self.scroll_limit, page) else {
                    return false;
                };
                self.scroll = scroll;
                true
            }
        }
    }

    pub(super) fn hints(&self) -> &'static str {
        if let Some(keys) = self.filter.keys() {
            return keys;
        }
        match self.level {
            Level::Groups => "/ search · ↑↓ select · Enter occurrences · [ ] pages",
            Level::Occurrences if self.show_other_occurrences => {
                "Enter evidence · o matches only · Esc findings"
            }
            Level::Occurrences if self.has_hidden_occurrences() => {
                "Enter evidence · o show others · Esc findings"
            }
            Level::Occurrences => "↑↓ select · Enter evidence · Esc findings",
            Level::Detail
                if self
                    .inspected_occurrence()
                    .and_then(FindingOccurrence::inspected_source)
                    .is_some() =>
            {
                "s source · # references · ↑↓ scroll · Esc back"
            }
            Level::Detail => "# references · ↑↓ scroll · Esc back",
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect, labels: &CatalogLabels) {
        self.apply_filter(labels);
        if area.width < MIN_WIDTH || area.height < MIN_HEIGHT.saturating_sub(4) {
            frame.render_widget(
                Paragraph::new("Terminal too small · resize · Esc back"),
                area,
            );
            return;
        }
        // Group/record counters belong to references; only conditional paging
        // or partial-evaluation coverage stays at the top.
        let mut summary_parts = Vec::new();
        if self.page.has_older {
            summary_parts.push("] Older page");
        }
        if self.page.evaluation_partial {
            summary_parts.push("Evaluation coverage partial");
        }
        let summary_text = summary_parts.join(" · ");
        let body = if summary_text.is_empty() {
            area
        } else {
            let [summary, body] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).areas(area);
            frame.render_widget(Paragraph::new(summary_text).style(label_style()), summary);
            body
        };
        let body = if matches!(self.level, Level::Groups)
            && let Some(field) = self.filter.field("Filter page:", body.width)
        {
            let [query, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).areas(body);
            frame.render_widget(Paragraph::new(field), query);
            rest
        } else {
            body
        };
        self.page_height = usize::from(body.height.saturating_sub(3)).max(1);
        match self.level {
            Level::Groups => self.draw_groups(frame, body, labels),
            Level::Occurrences => self.draw_occurrences(frame, body, labels),
            Level::Detail => self.draw_detail(frame, body, labels),
        }
    }

    fn draw_groups(&mut self, frame: &mut Frame, area: Rect, labels: &CatalogLabels) {
        if self.visible.is_empty() {
            let empty = match (
                self.page.groups.is_empty(),
                self.page.has_older,
                self.page.evaluation_partial,
                self.page.retained_mode,
            ) {
                (false, ..) => "No matching findings on this page.",
                (true, true, ..) => "No findings on this page. Press ] for older history.",
                (true, false, true, _) => {
                    "No findings on this page. Evaluation coverage is partial."
                }
                (true, false, false, RetainedFindingMode::BoundedScan) => {
                    "No findings on this page. Observation scan exhausted."
                }
                (true, false, false, RetainedFindingMode::Projected) => {
                    "No findings on this page. Retained scope exhausted."
                }
            };
            let text = format!(
                "{empty}\nCollection limit · latest 10 sessions per runtime updated within 48 hours.\nOpening saved history does not start collection and leaves scope unchanged."
            );
            frame.render_widget(
                Paragraph::new(text)
                    .wrap(Wrap { trim: true })
                    .block(panel(" Findings ")),
                area,
            );
            return;
        }
        let [list, info] = if area.width >= 96 {
            crate::components::columns(frame, area, Constraint::Percentage(62))
        } else {
            Layout::vertical([Constraint::Min(4), Constraint::Length(3)]).areas(area)
        };
        let latest = |group: &FindingGroup| {
            group
                .occurrences
                .iter()
                .map(|row| row.position.observed_at_unix_ns)
                .max()
                .unwrap_or(0)
        };
        let rows = self.visible.iter().enumerate().map(|(index, group)| {
            let group = &self.page.groups[*group];
            let impact = if group.severity == "error" {
                visible_text(&group.signal)
            } else {
                visible_text(&format!("{} · {}", group.severity, group.signal))
            };
            Row::new(vec![
                Cell::from(impact),
                Cell::from(visible_text(
                    labels.evidence_runtime(group.source_id.as_str()),
                )),
                Cell::from(time_format::timestamp(latest(group))),
            ])
            .style(theme::row(index))
        });
        let table = Table::new(
            rows,
            [
                Constraint::Fill(1),
                Constraint::Length(12),
                Constraint::Length(20),
            ],
        )
        .header(Row::new(["Impact", "Runtime", "Latest"]).style(heading_style()))
        .block(panel(" Findings "))
        .row_highlight_style(selection_style())
        .highlight_symbol("› ");
        frame.render_stateful_widget(table, list, &mut self.group);
        if let Some(group) = self.group() {
            let impact = if group.severity == "error" {
                visible_text(&group.signal)
            } else {
                visible_text(&format!("{} · {}", group.severity, group.signal))
            };
            let caption = format!(
                "Impact  {impact}\nRuntime  {}\nLatest  {}",
                visible_text(labels.evidence_runtime(group.source_id.as_str())),
                time_format::timestamp(latest(group)),
            );
            frame.render_widget(
                Paragraph::new(caption)
                    .wrap(Wrap { trim: true })
                    .block(panel(" Selected impact ")),
                info,
            );
        }
    }

    fn draw_occurrences(&mut self, frame: &mut Frame, area: Rect, labels: &CatalogLabels) {
        let Some(group) = self.group() else { return };
        let rows: Vec<_> = self
            .visible_occurrences
            .iter()
            .enumerate()
            .map(|(index, &original)| {
                let row = &group.occurrences[original];
                let (task, runtime) = owner(labels, row);
                let mut context = visible_text(&runtime);
                if self.show_other_occurrences && !self.matches_occurrence(group, row, labels) {
                    context = format!("outside filter · {context}");
                }
                Row::new([
                    Cell::from(vec![
                        Line::from(visible_text(task)),
                        Line::styled(context, label_style()),
                    ]),
                    Cell::from(time_format::timestamp(row.position.observed_at_unix_ns)),
                ])
                .height(2)
                .style(theme::row(index))
            })
            .collect();
        let count = self.visible_occurrences.len();
        let scope = if self.show_other_occurrences {
            format!("All {count} occurrences")
        } else if self.has_hidden_occurrences() {
            format!("{count} matching / {}", group.occurrences.len())
        } else {
            "Occurrences".into()
        };
        let title = format!(" {scope} · {} ", visible_text(&group.signal));
        let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(20)])
            .header(Row::new(["Task / runtime", "Observed"]).style(heading_style()))
            .block(panel(title))
            .row_highlight_style(selection_style())
            .highlight_symbol("› ");
        self.page_height = self.page_height.div_ceil(2);
        frame.render_stateful_widget(table, area, &mut self.occurrence);
    }

    fn draw_detail(&mut self, frame: &mut Frame, area: Rect, labels: &CatalogLabels) {
        let Some(group) = self.group() else { return };
        let Some(row) = self.selected_occurrence() else {
            return;
        };
        let (fields, title) = if self.references {
            let mut references = reference_fields(row);
            references.push(field(
                "Read mode",
                match self.page.retained_mode {
                    RetainedFindingMode::Projected => "Eligible records",
                    RetainedFindingMode::BoundedScan => "Scanned records",
                },
            ));
            references.push(field("Records scanned", self.page.scanned.to_string()));
            if self.page.has_older {
                references.push(field("Older records", "Available on older page"));
            }
            if self.page.evaluation_partial {
                references.push(field("Evaluation coverage", "Partial"));
            }
            (references, " References ")
        } else {
            let (task, runtime) = owner(labels, row);
            let mut fields = vec![
                field("Impact", group.signal.clone()),
                field("Task", task),
                field("Runtime", runtime),
                field(
                    "Observed",
                    time_format::timestamp(row.position.observed_at_unix_ns),
                ),
                field("Recorded as", group.kind),
            ];
            if group.severity != "error" {
                fields.push(field("Severity", &group.severity));
            }
            if !row.related_signals.is_empty() {
                fields.extend(
                    row.related_signals
                        .iter()
                        .map(|(label, _)| field("Also recorded", label)),
                );
            }
            let source = row.inspected_source();
            fields.push(field("Evidence", evidence_status(row, source.as_ref())));
            (fields, " Exact retained occurrence ")
        };
        let width = area.width.saturating_sub(2).max(1);
        let height = usize::from(area.height.saturating_sub(2)).max(1);
        let lines = fields
            .into_iter()
            .flat_map(|(label, value)| {
                let value = format!("{label}  {}", visible_text(&value));
                let label = label.to_owned();
                wrap_display_width(&value, usize::from(width))
                    .into_iter()
                    .map(move |text| {
                        if let Some(rest) = text.strip_prefix(&label) {
                            Line::from(vec![
                                Span::styled(label.clone(), label_style()),
                                Span::raw(rest.to_owned()),
                            ])
                        } else {
                            Line::from(text)
                        }
                    })
            })
            .collect::<Vec<_>>();
        self.page_height = height;
        self.scroll_limit = lines.len().saturating_sub(height);
        self.scroll = self.scroll.min(self.scroll_limit);
        frame.render_widget(
            Paragraph::new(
                lines
                    .into_iter()
                    .skip(self.scroll)
                    .take(height)
                    .collect::<Vec<_>>(),
            )
            .block(panel(title)),
            area,
        );
    }
}

fn owner<'a>(
    labels: &'a CatalogLabels,
    row: &FindingOccurrence,
) -> (&'a str, std::borrow::Cow<'a, str>) {
    labels.evidence_owner(
        &row.position.harness_id,
        row.identity.session_id.as_deref(),
        row.identity.worker_id.as_deref(),
    )
}

fn owner_ids(row: &FindingOccurrence) -> impl Iterator<Item = &str> {
    [
        row.identity.session_id.as_deref(),
        row.identity.turn_id.as_deref(),
        row.identity.worker_id.as_deref(),
    ]
    .into_iter()
    .flatten()
}

fn field(label: &str, value: impl Into<String>) -> (&str, String) {
    (label, value.into())
}

fn effective_availability(
    row: &FindingOccurrence,
    source: Option<&FindingSource>,
) -> FindingAvailability {
    if source.is_none() && row.availability == FindingAvailability::Available {
        FindingAvailability::Unavailable
    } else {
        row.availability
    }
}

fn reference_fields(row: &FindingOccurrence) -> Vec<(&str, String)> {
    let source = row.inspected_source();
    let mut fields = vec![
        field(
            "Eligibility",
            effective_availability(row, source.as_ref()).label(),
        ),
        field("Raw signals", (1 + row.related_signals.len()).to_string()),
        field("Source route", source_route(row, source.as_ref())),
        field("Source", &row.position.harness_id),
        field("Event", &row.position.event_id),
        field("Revision", row.position.revision.to_string()),
        field("Snapshot", row.position.snapshot_id.to_string()),
        field(
            "Observed Unix ns",
            row.position.observed_at_unix_ns.to_string(),
        ),
        field(
            "Scope",
            match row.identity.scope {
                ObservationScope::Source => "Source",
                ObservationScope::Session => "Session",
            },
        ),
    ];
    if let Some(outcome) = &row.evaluation {
        fields.extend([
            field("Trace", &outcome.trace_id),
            field("Evaluation revision", outcome.revision.to_string()),
            field("Coverage", "Current evaluation at read time"),
        ]);
    }
    for (label, value) in [
        ("Session", row.identity.session_id.as_deref()),
        ("Turn", row.identity.turn_id.as_deref()),
        ("Worker", row.identity.worker_id.as_deref()),
        ("Operation", row.identity.operation_id.as_deref()),
    ] {
        fields.extend(value.map(|value| field(label, value)));
    }
    fields.extend(
        row.details
            .iter()
            .map(|detail| field(&detail.label, &detail.value)),
    );
    for (signal, position) in &row.related_signals {
        let reveal_target = matches!(
            &source,
            Some(FindingSource::CompanionCommand { position: target, .. }) if target == position
        );
        fields.extend([
            field("Related signal", signal),
            field(
                if reveal_target {
                    "Reveal event"
                } else {
                    "Related event"
                },
                &position.event_id,
            ),
            field(
                if reveal_target {
                    "Reveal revision"
                } else {
                    "Related revision"
                },
                position.revision.to_string(),
            ),
        ]);
    }
    fields
}

fn source_route(row: &FindingOccurrence, source: Option<&FindingSource>) -> String {
    if row.availability == FindingAvailability::PermissionRequired {
        return FindingAvailability::PermissionRequired.label().into();
    }
    match source {
        Some(FindingSource::Command(_)) => "s · command source (capture unverified)".into(),
        Some(FindingSource::CompanionCommand { .. }) => {
            "s · companion command (capture unverified)".into()
        }
        Some(FindingSource::Telemetry(_)) => "s · request grant-checked span detail".into(),
        Some(FindingSource::Log(_)) => "s · request log text; capture unverified".into(),
        Some(FindingSource::Evaluation(_)) => {
            "s · grant-checked evaluation detail for the current revision".into()
        }
        None if row.availability == FindingAvailability::Available => {
            FindingAvailability::Unavailable.label().into()
        }
        None => row.availability.label().into(),
    }
}

fn evidence_status(row: &FindingOccurrence, source: Option<&FindingSource>) -> String {
    if row.availability == FindingAvailability::PermissionRequired {
        return "Permission required · request access through the existing content grant controls"
            .into();
    }
    if source.is_some() {
        return "Available · press s to inspect".into();
    }
    match row.availability {
        FindingAvailability::Available => "Source unavailable for this occurrence".into(),
        other => other.label().into(),
    }
}

fn move_cursor(state: &mut TableState, code: KeyCode, count: usize, page: usize) -> bool {
    let Some(selected) = moved(
        code,
        state.selected().unwrap_or(0),
        count.saturating_sub(1),
        page,
    ) else {
        return false;
    };
    state.select((count != 0).then_some(selected));
    true
}

fn moved(code: KeyCode, current: usize, end: usize, page: usize) -> Option<usize> {
    match code {
        KeyCode::Down | KeyCode::Char('j') => Some(current.saturating_add(1).min(end)),
        KeyCode::Up | KeyCode::Char('k') => Some(current.saturating_sub(1)),
        KeyCode::PageDown => Some(current.saturating_add(page).min(end)),
        KeyCode::PageUp => Some(current.saturating_sub(page)),
        KeyCode::Home => Some(0),
        KeyCode::End => Some(end),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn a_telemetry_finding_reuses_only_the_exact_snapshot_and_worker() {
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let mut identity = ObservationIdentity::session("session");
        identity.turn_id = Some("turn".into());
        identity.worker_id = Some("worker".into());
        let entry = crate::TelemetrySpanEntry {
            history_identity: "retained-history".into(),
            source_id: source.clone(),
            native_source_id: Some("harness.codex.fixture".into()),
            trace_id: "1".repeat(32),
            span_id: "2".repeat(16),
            session_id: "session".into(),
            turn_id: Some("turn".into()),
            worker_id: Some("worker".into()),
            snapshot_id: 10.into(),
        };
        let mut row = FindingOccurrence {
            position: ObservationPosition {
                observed_at_unix_ns: 20,
                harness_id: source.as_str().to_owned(),
                event_id: format!("otlp:{}:{}", entry.trace_id, entry.span_id),
                revision: 0,
                snapshot_id: 10.into(),
            },
            identity,
            evaluation: None,
            source: Some(FindingSource::Telemetry(Box::new(entry.clone()))),
            details: Vec::new(),
            related_signals: Vec::new(),
            availability: FindingAvailability::Available,
        };
        assert_eq!(
            row.inspected_source(),
            Some(FindingSource::Telemetry(Box::new(entry)))
        );
        row.position.snapshot_id = 11.into();
        assert!(row.inspected_source().is_none());
        row.position.snapshot_id = 10.into();
        row.position.revision = 1;
        assert!(row.inspected_source().is_none());
        row.position.revision = 0;
        row.identity.worker_id = None;
        assert!(row.inspected_source().is_none());
    }

    #[test]
    fn finding_drilldown_keeps_group_occurrence_and_exact_scope_at_three_widths() {
        let source = ExtensionId::parse("harness.codex.fixture").unwrap();
        let one = |event: &str, worker: &str, revision| {
            let suffix = if worker == "worker-b" { "" } else { "-suffix" };
            let mut identity = ObservationIdentity::session(format!("fixture-session{suffix}"));
            identity.turn_id = Some(format!("fixture-turn{suffix}"));
            identity.worker_id = Some(worker.into());
            FindingOccurrence {
                position: ObservationPosition {
                    observed_at_unix_ns: 12,
                    harness_id: source.as_str().to_owned(),
                    event_id: event.into(),
                    revision,
                    snapshot_id: 88.into(),
                },
                identity,
                evaluation: None,
                details: vec![MetricRow {
                    label: "Reason".into(),
                    value: "confirmed-fixture".into(),
                }],
                source: Some(FindingSource::Command(event.into())),
                related_signals: Vec::new(),
                availability: FindingAvailability::Available,
            }
        };
        let page = FindingsPage {
            groups: vec![FindingGroup {
                source_id: source.clone(),
                kind: "Lifecycle",
                severity: "error".into(),
                signal: "Recorded fixture failure".into(),
                occurrences: vec![
                    one("fixture-event-a", "worker-b-suffix", 1),
                    one("fixture-event-b", "worker-b", 3),
                ],
            }],
            snapshot_id: 88.into(),
            scanned: 7,
            has_older: true,
            evaluation_partial: false,
            retained_mode: RetainedFindingMode::Projected,
        };
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut browser = Browser::new(page.clone());
            let labels = CatalogLabels::default();
            let press = |browser: &mut Browser, key| browser.key(key, &labels);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut render = |browser: &mut Browser| {
                terminal
                    .draw(|frame| browser.draw(frame, frame.area(), &labels))
                    .unwrap();
                terminal
                    .backend()
                    .buffer()
                    .content()
                    .chunks(usize::from(width))
                    .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let grouped = render(&mut browser);
            for marker in [
                "] Older page",
                "Impact",
                "Runtime",
                "Latest",
                "Recorded fixture",
                "Codex",
            ] {
                assert!(
                    grouped.contains(marker),
                    "{width}×{height}: {marker}\n{grouped}"
                );
            }
            for removed in [
                "1 group",
                "2 occurrences ·",
                "eligible records",
                "Items",
                "Severity",
            ] {
                assert!(
                    !grouped.contains(removed),
                    "{width}×{height}: {removed}\n{grouped}"
                );
            }
            assert!(
                grouped
                    .lines()
                    .flat_map(|line| line.split('│'))
                    .any(|cells| { cells.contains("Recorded fixture") && cells.contains("Codex") }),
                "{grouped}"
            );
            assert!(browser.hints().contains("Enter occurrences"));
            assert!(press(&mut browser, KeyCode::Enter));
            assert!(press(&mut browser, KeyCode::Down));
            let listing = render(&mut browser);
            assert!(
                listing.contains("Occurrences")
                    && listing.contains("Recorded fixture failure")
                    && listing.contains("Worker outside catalog"),
                "{listing}"
            );
            assert!(!listing.contains("signals"), "{listing}");
            assert!(!listing.contains("fixture-event-b"));
            assert!(press(&mut browser, KeyCode::Enter));
            let details = render(&mut browser);
            for marker in [
                "Exact retained occurrence",
                "Impact  Recorded fixture failure",
                "Task  Worker outside catalog",
                "Runtime  Codex",
                "Recorded as  Lifecycle",
                "Evidence  Available · press s to inspect",
            ] {
                assert!(
                    details.contains(marker),
                    "{width}×{height}: {marker}\n{details}"
                );
            }
            for removed in ["Severity", "Next action", "Signals  ", "Action / target"] {
                assert!(
                    !details.contains(removed),
                    "{width}×{height}: {removed}\n{details}"
                );
            }
            assert!(!details.contains("fixture-event-b"));
            assert!(press(&mut browser, KeyCode::Char('#')));
            let refs = render(&mut browser);
            for marker in [
                "References",
                "Event  fixture-event-b",
                "Revision  3",
                "Snapshot  88",
                "fixture-session",
                "fixture-turn",
                "worker-b",
                "Eligibility  Source route available",
                "Raw signals  1",
                "Source route  s · command source",
                "Read mode  Eligible records",
                "Records scanned  7",
            ] {
                assert!(refs.contains(marker), "{width}×{height}: {marker}\n{refs}");
            }
            assert!(!refs.contains("fixture-event-a"));
            assert!(press(&mut browser, KeyCode::Esc));
            assert!(press(&mut browser, KeyCode::Esc));
            assert_eq!(
                browser.selected_occurrence().unwrap().position.event_id,
                "fixture-event-b"
            );
            assert!(press(&mut browser, KeyCode::Esc));
            assert_eq!(browser.group.selected(), Some(0));
            for key in std::iter::once(KeyCode::Char('/'))
                .chain("worker-b-suffix worker-b".chars().map(KeyCode::Char))
                .chain([KeyCode::Enter])
            {
                assert!(press(&mut browser, key));
            }
            assert!(render(&mut browser).contains("No matching findings on this page."));
            for key in [KeyCode::Esc, KeyCode::Char('/')]
                .into_iter()
                .chain("ERROR WORKER-B".chars().map(KeyCode::Char))
                .chain([KeyCode::Enter])
            {
                assert!(press(&mut browser, key));
            }
            assert!(render(&mut browser).contains("Recorded fixture"));
            assert!(press(&mut browser, KeyCode::Enter));
            assert!(render(&mut browser).contains("1 matching / 2"));
            assert!(press(&mut browser, KeyCode::Up));
            assert!(press(&mut browser, KeyCode::Enter));
            assert_eq!(
                browser.inspected_occurrence().unwrap().inspected_source(),
                Some(FindingSource::Command("fixture-event-b".into()))
            );
            assert!(press(&mut browser, KeyCode::Esc));
            assert!(press(&mut browser, KeyCode::Char('o')));
            assert!(render(&mut browser).contains("All 2 occurrences"));
            assert_eq!(
                browser.selected_occurrence().unwrap().position.event_id,
                "fixture-event-b"
            );
            assert!(press(&mut browser, KeyCode::Up));
            assert_eq!(
                browser.selected_occurrence().unwrap().position.event_id,
                "fixture-event-a"
            );
            assert!(press(&mut browser, KeyCode::Char('o')));
            assert_eq!(
                browser.selected_occurrence().unwrap().position.event_id,
                "fixture-event-b"
            );
            assert!(press(&mut browser, KeyCode::Esc));
            for term in ["FIXTURE-SESSION", "FIXTURE-TURN"] {
                browser.set_filter(Filter::with_query(format!("recORdeD {term}")));
                assert!(press(&mut browser, KeyCode::Enter));
                assert!(render(&mut browser).contains("1 matching / 2"));
                assert_eq!(
                    browser.selected_occurrence().unwrap().position.event_id,
                    "fixture-event-b"
                );
                assert!(press(&mut browser, KeyCode::Esc));
            }
            browser.set_filter(Filter::with_query("reco worker".into()));
            assert!(press(&mut browser, KeyCode::Enter));
            let filtered = render(&mut browser);
            assert!(filtered.contains("Occurrences"), "{filtered}");
            assert!(!filtered.contains("2 signals"), "{filtered}");
            assert!(press(&mut browser, KeyCode::Esc));
            assert!(press(&mut browser, KeyCode::Esc));
            assert!(!press(&mut browser, KeyCode::Esc));
        }
    }

    #[test]
    fn outside_filter_marker_stays_visible_at_compact_widths() {
        let source = ExtensionId::parse("harness.codex.fixture").unwrap();
        let mut labels = CatalogLabels::default();
        for (session, worker, name) in [
            ("session-exact", "worker-exact", "Checkout reconciliation"),
            (
                "session-exact-sibling",
                "worker-exact-sibling",
                "Checkout reconciliation sibling",
            ),
        ] {
            labels.insert_test_owner(
                source.as_str(),
                session,
                Some(worker),
                name,
                "checkout-payment-reconciliation-long-project",
                "Codex",
            );
        }
        let one = |event: &str, session: &str, worker: &str, revision| FindingOccurrence {
            position: ObservationPosition {
                observed_at_unix_ns: 12,
                harness_id: source.as_str().to_owned(),
                event_id: event.into(),
                revision,
                snapshot_id: 88.into(),
            },
            identity: {
                let mut identity = ObservationIdentity::session(session);
                identity.worker_id = Some(worker.into());
                identity
            },
            evaluation: None,
            details: Vec::new(),
            source: None,
            related_signals: Vec::new(),
            availability: FindingAvailability::RecordedMetadataOnly,
        };
        let page = FindingsPage {
            groups: vec![FindingGroup {
                source_id: source.clone(),
                kind: "Lifecycle",
                severity: "error".into(),
                signal: "Recorded fixture failure".into(),
                occurrences: vec![
                    one("exact-event", "session-exact", "worker-exact", 1),
                    one(
                        "sibling-event",
                        "session-exact-sibling",
                        "worker-exact-sibling",
                        2,
                    ),
                ],
            }],
            snapshot_id: 88.into(),
            scanned: 2,
            has_older: false,
            evaluation_partial: false,
            retained_mode: RetainedFindingMode::Projected,
        };
        for (width, height) in [(80, 24), (60, 18)] {
            let mut browser = Browser::new(page.clone());
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut render = |browser: &mut Browser| {
                terminal
                    .draw(|frame| browser.draw(frame, frame.area(), &labels))
                    .unwrap();
                terminal
                    .backend()
                    .buffer()
                    .content()
                    .chunks(usize::from(width))
                    .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            browser.set_filter(Filter::with_query("SESSION-EXACT".into()));
            assert!(browser.key(KeyCode::Enter, &labels));
            let listing = render(&mut browser);
            assert!(
                listing.contains("1 matching / 2"),
                "{width}×{height}: {listing}"
            );
            assert_eq!(
                browser.selected_occurrence().unwrap().position.event_id,
                "exact-event"
            );
            assert!(browser.key(KeyCode::Char('o'), &labels));
            let screen = render(&mut browser);
            assert!(
                screen.contains("All 2 occurrences"),
                "{width}×{height}: {screen}"
            );
            assert!(
                screen.lines().any(|line| line.contains("outside filter")),
                "{width}×{height}: marker clipped\n{screen}"
            );
        }
    }

    #[test]
    fn empty_findings_keep_enter_and_back_safe() {
        let mut browser = Browser::new(FindingsPage {
            groups: Vec::new(),
            snapshot_id: 0.into(),
            scanned: 0,
            has_older: false,
            evaluation_partial: false,
            retained_mode: RetainedFindingMode::Projected,
        });
        let labels = CatalogLabels::default();
        assert!(browser.key(KeyCode::Enter, &labels));
        assert!(!browser.key(KeyCode::Esc, &labels));
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| browser.draw(frame, frame.area(), &labels))
            .unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(screen.contains("No findings on this page."));
        let normalized = screen.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            normalized.contains("latest 10 sessions per runtime"),
            "{screen}"
        );
        assert!(
            normalized.contains("Opening saved history does not start collection"),
            "{screen}"
        );
    }

    #[test]
    fn content_grant_denial_marks_the_inspected_finding_permission_required() {
        let source = ExtensionId::parse("harness.codex.fixture").unwrap();
        let row = FindingOccurrence {
            position: ObservationPosition {
                observed_at_unix_ns: 12,
                harness_id: source.as_str().to_owned(),
                event_id: "fixture-event".into(),
                revision: 0,
                snapshot_id: 88.into(),
            },
            identity: ObservationIdentity::session("fixture-session"),
            evaluation: None,
            details: Vec::new(),
            source: Some(FindingSource::Command("opaque".into())),
            related_signals: Vec::new(),
            availability: FindingAvailability::Available,
        };
        let page = FindingsPage {
            groups: vec![FindingGroup {
                source_id: source,
                kind: "Tool",
                severity: "error".into(),
                signal: "shell · failed".into(),
                occurrences: vec![row],
            }],
            snapshot_id: 88.into(),
            scanned: 1,
            has_older: false,
            evaluation_partial: false,
            retained_mode: RetainedFindingMode::Projected,
        };
        let labels = CatalogLabels::default();
        let mut browser = Browser::new(page);
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        let render = |browser: &mut Browser, terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|frame| browser.draw(frame, frame.area(), &labels))
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        render(&mut browser, &mut terminal);
        assert!(browser.key(KeyCode::Enter, &labels));
        assert!(browser.key(KeyCode::Enter, &labels));
        assert!(
            browser
                .inspected_occurrence()
                .unwrap()
                .inspected_source()
                .is_some()
        );
        browser.mark_selected_permission_required();
        let screen = render(&mut browser, &mut terminal);
        assert!(
            screen.contains("Evidence  Permission required · request access through the existing content grant controls"),
            "{screen}"
        );
        assert!(!screen.contains("s · command source"), "{screen}");
        assert!(browser.key(KeyCode::Char('#'), &labels));
        let refs = render(&mut browser, &mut terminal);
        assert!(refs.contains("Eligibility  Permission required"), "{refs}");
        assert!(refs.contains("Source route  Permission required"), "{refs}");
        assert!(!refs.contains("s · command source"), "{refs}");
    }
    #[test]
    fn finding_availability_states_are_explicit_and_never_infer_a_source() {
        let source = ExtensionId::parse("harness.fixture").unwrap();
        for (availability, label, evidence) in [
            (
                FindingAvailability::RecordedMetadataOnly,
                "Recorded metadata only",
                "Recorded metadata only",
            ),
            (
                FindingAvailability::NotCaptured,
                "Not captured",
                "Not captured",
            ),
            (
                FindingAvailability::Unsupported,
                "Unsupported for this evidence",
                "Unsupported for this evidence",
            ),
            (
                FindingAvailability::SourceUnavailable,
                "Source unavailable",
                "Source unavailable",
            ),
            (
                FindingAvailability::PermissionRequired,
                "Permission required",
                "Permission required · request access through the existing content grant controls",
            ),
            (
                FindingAvailability::Unavailable,
                "Unavailable for this occurrence",
                "Unavailable for this occurrence",
            ),
        ] {
            let page = FindingsPage {
                groups: vec![FindingGroup {
                    source_id: source.clone(),
                    kind: "Check",
                    severity: "error".into(),
                    signal: "test · failed".into(),
                    occurrences: vec![FindingOccurrence {
                        position: ObservationPosition {
                            observed_at_unix_ns: 12,
                            harness_id: source.as_str().to_owned(),
                            event_id: "fixture-event".into(),
                            revision: 0,
                            snapshot_id: 88.into(),
                        },
                        identity: ObservationIdentity::session("fixture-session"),
                        evaluation: None,
                        details: Vec::new(),
                        source: None,
                        related_signals: Vec::new(),
                        availability,
                    }],
                }],
                snapshot_id: 88.into(),
                scanned: 1,
                has_older: false,
                evaluation_partial: false,
                retained_mode: RetainedFindingMode::Projected,
            };
            let mut browser = Browser::new(page);
            let labels = CatalogLabels::default();
            let mut terminal = Terminal::new(TestBackend::new(160, 24)).unwrap();
            let render = |browser: &mut Browser, terminal: &mut Terminal<TestBackend>| {
                terminal
                    .draw(|frame| browser.draw(frame, frame.area(), &labels))
                    .unwrap();
                terminal
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
            };
            render(&mut browser, &mut terminal);
            assert!(browser.key(KeyCode::Enter, &labels));
            assert!(browser.key(KeyCode::Enter, &labels));
            let screen = render(&mut browser, &mut terminal);
            assert!(
                screen.contains(&format!("Evidence  {evidence}")),
                "{screen}"
            );
            for removed in [
                "Next action",
                "configured exporter",
                "Check the owning agent",
                "Use the owning agent terminal",
            ] {
                assert!(!screen.contains(removed), "{removed}\n{screen}");
            }
            assert!(!screen.contains("s source"), "{screen}");
            assert!(browser.key(KeyCode::Char('#'), &labels));
            let refs = render(&mut browser, &mut terminal);
            assert!(refs.contains(&format!("Eligibility  {label}")), "{refs}");
            assert!(refs.contains("Raw signals  1"), "{refs}");
            assert!(refs.contains("Source route  "), "{refs}");
            assert!(!refs.contains("Next action"), "{refs}");
        }
    }

    #[test]
    fn stale_or_invalid_source_selector_falls_back_to_the_generic_state() {
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let entry = crate::TelemetrySpanEntry {
            history_identity: "retained-history".into(),
            source_id: source.clone(),
            native_source_id: None,
            trace_id: "1".repeat(32),
            span_id: "2".repeat(16),
            session_id: "session".into(),
            turn_id: None,
            worker_id: None,
            snapshot_id: 10.into(),
        };
        let row = FindingOccurrence {
            position: ObservationPosition {
                observed_at_unix_ns: 20,
                harness_id: source.as_str().to_owned(),
                event_id: format!("otlp:{}:{}", entry.trace_id, entry.span_id),
                revision: 0,
                snapshot_id: 11.into(),
            },
            identity: ObservationIdentity::session("session"),
            evaluation: None,
            details: Vec::new(),
            related_signals: Vec::new(),
            availability: FindingAvailability::Available,
            source: Some(FindingSource::Telemetry(Box::new(entry))),
        };
        let page = FindingsPage {
            groups: vec![FindingGroup {
                source_id: source,
                kind: "Trace",
                severity: "error".into(),
                signal: "Reported span error".into(),
                occurrences: vec![row],
            }],
            snapshot_id: 11.into(),
            scanned: 1,
            has_older: false,
            evaluation_partial: false,
            retained_mode: RetainedFindingMode::Projected,
        };
        let labels = CatalogLabels::default();
        let mut browser = Browser::new(page);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let render = |browser: &mut Browser, terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|frame| browser.draw(frame, frame.area(), &labels))
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        render(&mut browser, &mut terminal);
        assert!(browser.key(KeyCode::Enter, &labels));
        assert!(browser.key(KeyCode::Enter, &labels));
        let screen = render(&mut browser, &mut terminal);
        assert!(
            screen.contains("Evidence  Source unavailable for this occurrence"),
            "{screen}"
        );
        assert!(!screen.contains("configured exporter"), "{screen}");
        assert!(!screen.contains("s source"), "{screen}");
        assert!(browser.key(KeyCode::Char('#'), &labels));
        let refs = render(&mut browser, &mut terminal);
        assert!(
            refs.contains("Source route  Unavailable for this occurrence"),
            "{refs}"
        );
        assert!(
            refs.contains("Eligibility  Unavailable for this occurrence"),
            "{refs}"
        );
    }

    #[test]
    fn findings_group_by_actionable_impact_across_workers_and_keep_exact_occurrences() {
        let source = ExtensionId::parse("harness.codex.fixture").unwrap();
        let occurrence =
            |event: &str, session: &str, worker: &str, turn: &str, at: u64, revision| {
                let mut identity = ObservationIdentity::session(session);
                identity.worker_id = Some(worker.into());
                identity.turn_id = Some(turn.into());
                FindingOccurrence {
                    position: ObservationPosition {
                        observed_at_unix_ns: at,
                        harness_id: source.as_str().to_owned(),
                        event_id: event.into(),
                        revision,
                        snapshot_id: 88.into(),
                    },
                    identity,
                    evaluation: None,
                    details: Vec::new(),
                    source: Some(FindingSource::Command(event.into())),
                    related_signals: Vec::new(),
                    availability: FindingAvailability::Available,
                }
            };
        let page = FindingsPage {
            groups: vec![
                FindingGroup {
                    source_id: source.clone(),
                    kind: "Check",
                    severity: "error".into(),
                    signal: "test · failed".into(),
                    occurrences: vec![
                        occurrence("event-a", "session-a", "worker-a", "turn-a", 10, 0),
                        occurrence("event-b", "session-b", "worker-b", "turn-b", 20, 0),
                    ],
                },
                FindingGroup {
                    source_id: source.clone(),
                    kind: "Trace",
                    severity: "error".into(),
                    signal: "Reported span error".into(),
                    occurrences: vec![occurrence(
                        "span-event",
                        "session-c",
                        "worker-c",
                        "turn-c",
                        15,
                        0,
                    )],
                },
            ],
            snapshot_id: 88.into(),
            scanned: 3,
            has_older: false,
            evaluation_partial: false,
            retained_mode: RetainedFindingMode::Projected,
        };
        let labels = CatalogLabels::default();
        let mut browser = Browser::new(page);
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        let render = |browser: &mut Browser, terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|frame| browser.draw(frame, frame.area(), &labels))
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .chunks(120)
                .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let grouped = render(&mut browser, &mut terminal);
        for marker in [
            "Impact",
            "Runtime",
            "Latest",
            "test · failed",
            "Reported span error",
        ] {
            assert!(grouped.contains(marker), "{marker}\n{grouped}");
        }
        for removed in [
            "1 group",
            "2 groups",
            "signals",
            "eligible records",
            "Severity",
        ] {
            assert!(!grouped.contains(removed), "{removed}\n{grouped}");
        }
        assert!(browser.key(KeyCode::Enter, &labels));
        let occurrences = render(&mut browser, &mut terminal);
        assert!(occurrences.contains("Occurrences"), "{occurrences}");
        assert!(!occurrences.contains("signals"), "{occurrences}");
        assert!(browser.key(KeyCode::Down, &labels));
        assert!(browser.key(KeyCode::Enter, &labels));
        let detail = render(&mut browser, &mut terminal);
        assert!(detail.contains("Impact  test · failed"), "{detail}");
        assert!(detail.contains("Task"), "{detail}");
        assert!(!detail.contains("Reported span error"), "{detail}");
        assert!(browser.key(KeyCode::Char('#'), &labels));
        let references = render(&mut browser, &mut terminal);
        for marker in [
            "Event  event-b",
            "Snapshot  88",
            "session-b",
            "turn-b",
            "worker-b",
            "Raw signals  1",
            "Read mode  Eligible records",
            "Records scanned  3",
        ] {
            assert!(references.contains(marker), "{marker}\n{references}");
        }
        assert!(!references.contains("event-a"), "{references}");
        assert!(!references.contains("span-event"), "{references}");
    }
}
