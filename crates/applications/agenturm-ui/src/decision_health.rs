//! Compact Home decision-health strip and bounded diagnostics detail.
//!
//! This module is a renderer and state machine only. The app projection
//! supplies safe display labels and closed condition text; raw source,
//! session, worker, turn, event and path values never belong in this model.
//! Collector limitations stay in their own section, separate from recorded
//! agent failures. Incomplete or unknown coverage can never render as a
//! blanket all-clear, and there is at most one recovery action on screen.
//!
//! The detail view remembers the model origin (safe originating task label)
//! captured when it opens so Esc returns to that exact task even if the Home
//! selection changes while diagnostics are open.

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::{components, heading_style, theme};

pub const MAX_DISPLAYED_COLLECTOR_ISSUES: usize = 12;
pub const MAX_DISPLAYED_AGENT_FAILURES: usize = 8;
const RUN_FALLBACK: &str = "Recorded run";

/// Closed collector-condition vocabulary adapted from ER-10 diagnostics.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum CollectorCondition {
    SourceError,
    PermissionDenied,
    DelayedCollection,
    BackfillCap,
    SavedHistory,
    CollectionLimited,
    MetadataOnly,
    UnsupportedRevisionLinkage,
    UnsupportedClass,
    UnknownCoverage,
}

impl CollectorCondition {
    pub const fn label(self) -> &'static str {
        match self {
            Self::SourceError => "Source error",
            Self::PermissionDenied => "Permission denied",
            Self::DelayedCollection => "Delayed collection",
            Self::BackfillCap => "Backfill cap",
            Self::SavedHistory => "Saved history (bounded page)",
            Self::CollectionLimited => "Collection limited",
            Self::MetadataOnly => "Metadata-only evidence",
            Self::UnsupportedRevisionLinkage => "Unsupported revision linkage",
            Self::UnsupportedClass => "Unsupported evidence class",
            Self::UnknownCoverage => "Unknown coverage",
        }
    }

    /// Lower is more urgent when only one recovery action can be shown.
    pub const fn priority(self) -> u8 {
        match self {
            Self::SourceError => 0,
            Self::PermissionDenied => 1,
            Self::DelayedCollection => 2,
            Self::BackfillCap => 3,
            Self::SavedHistory => 4,
            Self::CollectionLimited => 5,
            Self::MetadataOnly => 6,
            Self::UnsupportedRevisionLinkage => 7,
            Self::UnsupportedClass => 8,
            Self::UnknownCoverage => 9,
        }
    }

    /// One safe action. None enables capture, starts collection, widens a
    /// content grant or executes a command.
    pub const fn action(self) -> RecoveryAction {
        match self {
            Self::SourceError => RecoveryAction {
                kind: RecoveryActionKind::CheckSource,
                label: "Check source status; saved history stays readable",
            },
            Self::PermissionDenied => RecoveryAction {
                kind: RecoveryActionKind::ReviewGrantControls,
                label: "Use existing content grant controls; no grant is changed here",
            },
            Self::DelayedCollection => RecoveryAction {
                kind: RecoveryActionKind::RunExplicitCollection,
                label: "Run explicit collection, then reopen diagnostics",
            },
            Self::BackfillCap => RecoveryAction {
                kind: RecoveryActionKind::ReviewSavedHistory,
                label: "Read retained saved history; backfill does not widen",
            },
            Self::SavedHistory => RecoveryAction {
                kind: RecoveryActionKind::OpenSavedHistory,
                label: "Open saved history for this scope; do not infer omitted events",
            },
            Self::CollectionLimited => RecoveryAction {
                kind: RecoveryActionKind::OpenSavedHistory,
                label: "Open saved history; a missing event is not proven",
            },
            Self::MetadataOnly => RecoveryAction {
                kind: RecoveryActionKind::CheckRawOutput,
                label: "Check the owning agent or exporter for raw output",
            },
            Self::UnsupportedRevisionLinkage => RecoveryAction {
                kind: RecoveryActionKind::UseChronology,
                label: "Use chronological review evidence; no exact revision link is available",
            },
            Self::UnsupportedClass => RecoveryAction {
                kind: RecoveryActionKind::UseSupportedClasses,
                label: "Use supported evidence classes; unsupported is not zero",
            },
            Self::UnknownCoverage => RecoveryAction {
                kind: RecoveryActionKind::InspectCollectionStatus,
                label: "Inspect source collection status; unknown is not zero",
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentFailureKind {
    Failed,
}

impl AgentFailureKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Failed => "Agent failed",
        }
    }

    pub const fn action(self) -> RecoveryAction {
        match self {
            Self::Failed => RecoveryAction {
                kind: RecoveryActionKind::InspectFailedTask,
                label: "Inspect the failed task; collector status stays separate",
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryActionKind {
    CheckSource,
    ReviewGrantControls,
    RunExplicitCollection,
    ReviewSavedHistory,
    OpenSavedHistory,
    CheckRawOutput,
    UseChronology,
    UseSupportedClasses,
    InspectCollectionStatus,
    InspectFailedTask,
    RefreshBoundedHistory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveryAction {
    pub kind: RecoveryActionKind,
    pub label: &'static str,
}

/// One collector-side condition for one safe display scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CollectorHealthIssue {
    pub condition: CollectorCondition,
    /// Safe display label (runtime or task + runtime), never a raw identifier.
    pub scope: String,
    /// Safe labels for affected evidence classes; empty means source-wide.
    pub affected: Vec<String>,
    pub detail: String,
}

impl CollectorHealthIssue {
    pub fn new(
        condition: CollectorCondition,
        scope: impl Into<String>,
        affected: Vec<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            condition,
            scope: scope.into(),
            affected,
            detail: detail.into(),
        }
    }
}

/// One recorded failed agent, kept separate from collector limitations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentFailureItem {
    pub task: String,
    pub project: Option<String>,
    pub runtime: String,
    pub kind: AgentFailureKind,
}

impl AgentFailureItem {
    pub fn new(
        task: impl Into<String>,
        project: Option<String>,
        runtime: impl Into<String>,
    ) -> Self {
        let runtime = runtime.into();
        let task = usable_failure_task(&task.into())
            .unwrap_or_else(|| derived_failure_task(project.as_deref(), &runtime));
        Self {
            task,
            project,
            runtime,
            kind: AgentFailureKind::Failed,
        }
    }
}

fn usable_failure_task(task: &str) -> Option<String> {
    let trimmed = task.trim();
    if trimmed.is_empty()
        || trimmed.contains(['/', '\\'])
        || trimmed.chars().any(char::is_control)
        || trimmed.eq_ignore_ascii_case("Untitled task")
        || trimmed.eq_ignore_ascii_case("Unnamed task")
    {
        return None;
    }
    Some(trimmed.chars().take(80).collect())
}

/// Project/runtime-derived fallback so anonymous runs stay distinguishable
/// without an "Untitled task" counter.
fn derived_failure_task(project: Option<&str>, runtime: &str) -> String {
    let project = project.map(str::trim).filter(|value| {
        !value.is_empty() && !value.contains(['/', '\\']) && !value.chars().any(char::is_control)
    });
    if let Some(project) = project {
        return format!("{project} run");
    }
    let runtime = runtime.trim();
    if !runtime.is_empty() && !runtime.eq_ignore_ascii_case("Unknown runtime") {
        return format!("{runtime} run");
    }
    RUN_FALLBACK.to_owned()
}

/// Explicit bounded-saved-history freshness. No wall-clock inference and no
/// claim of global history completeness live here.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HealthFreshness {
    pub saved_history: bool,
    pub page_truncated: bool,
    pub collection_truncated: bool,
    pub backfill_limited: bool,
    pub collector_delayed: bool,
    pub source_error: bool,
    pub observations_loaded: usize,
    pub observations_scanned: usize,
    pub sources_reported: usize,
    pub sources_seen: usize,
    pub runs_reported: usize,
    pub runs_seen: usize,
    pub outside_window: usize,
    pub outside_cap: usize,
    pub scan_partial: bool,
    pub handles_partial: bool,
    pub sources_truncated: bool,
    pub run_scopes_truncated: bool,
    pub agent_coverage_incomplete: bool,
    pub retained_observations: Option<u64>,
    pub receipt_sequence: Option<u64>,
}

impl HealthFreshness {
    pub fn is_incomplete(&self) -> bool {
        self.page_truncated
            || self.collection_truncated
            || self.backfill_limited
            || self.collector_delayed
            || self.source_error
            || self.sources_truncated
            || self.run_scopes_truncated
            || self.outside_window > 0
            || self.outside_cap > 0
            || self.scan_partial
            || self.handles_partial
            || self.agent_coverage_incomplete
    }

    pub fn freshness_line(&self) -> String {
        let mut parts = vec![if self.saved_history {
            "Saved history".to_owned()
        } else {
            "Saved history unavailable".to_owned()
        }];
        if self.page_truncated {
            parts.push("Page limited · earlier observations omitted".into());
        }
        if self.collection_truncated {
            parts.push("Collection limited".into());
        }
        if self.backfill_limited {
            if self.outside_window > 0 || self.outside_cap > 0 {
                parts.push(format!(
                    "Backfill cap · {} outside window · {} outside session cap",
                    self.outside_window, self.outside_cap
                ));
            } else {
                parts.push("Backfill cap applied".into());
            }
        }
        if self.collector_delayed {
            parts.push("Collector delayed".into());
        }
        if self.source_error {
            parts.push("Source error".into());
        }
        if self.sources_truncated {
            parts.push("Source list limited".into());
        }
        if self.run_scopes_truncated {
            parts.push("Run list limited".into());
        }
        if self.scan_partial || self.handles_partial {
            parts.push("Discovery partial".into());
        }
        if self.agent_coverage_incomplete {
            parts.push("Summary coverage partial".into());
        }
        if !self.is_incomplete() && self.saved_history {
            parts.push("Loaded page complete for this bounded scan only".into());
        }
        parts.join(" · ")
    }

    pub fn bounds_line(&self) -> String {
        let mut parts = vec![format!(
            "{} observations loaded · {} scanned",
            self.observations_loaded, self.observations_scanned
        )];
        if self.sources_seen > 0 || self.sources_reported > 0 {
            parts.push(format!(
                "{} of {} sources shown",
                self.sources_reported, self.sources_seen
            ));
        }
        if self.runs_seen > 0 || self.runs_reported > 0 {
            parts.push(format!(
                "{} of {} runs shown",
                self.runs_reported, self.runs_seen
            ));
        }
        match self.retained_observations {
            Some(retained) => parts.push(format!("retained observations {retained}")),
            None => parts.push("retained observations unknown".into()),
        }
        match self.receipt_sequence {
            Some(sequence) => parts.push(format!("receipt sequence {sequence}")),
            None => parts.push("receipt sequence unknown".into()),
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HealthCoverage {
    #[default]
    Unknown,
    Limited,
    BoundedComplete,
}

impl HealthCoverage {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Coverage unknown",
            Self::Limited => "Coverage limited",
            Self::BoundedComplete => "Loaded page covered (bounded)",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HealthStatus {
    NeedsAttention,
    CoverageLimited,
    CoverageUnknown,
    CoveredOnPage,
}

impl HealthStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::NeedsAttention => "Needs attention",
            Self::CoverageLimited => "Coverage limited",
            Self::CoverageUnknown => "Coverage unknown",
            Self::CoveredOnPage => "Loaded page covered",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionHealthModel {
    pub coverage: HealthCoverage,
    pub freshness: HealthFreshness,
    pub collector_issues: Vec<CollectorHealthIssue>,
    pub agent_failures: Vec<AgentFailureItem>,
    pub collector_truncated: bool,
    pub agent_truncated: bool,
}

impl Default for DecisionHealthModel {
    fn default() -> Self {
        Self {
            coverage: HealthCoverage::Unknown,
            freshness: HealthFreshness::default(),
            collector_issues: Vec::new(),
            agent_failures: Vec::new(),
            collector_truncated: false,
            agent_truncated: false,
        }
    }
}

impl DecisionHealthModel {
    pub fn has_attention(&self) -> bool {
        !self.collector_issues.is_empty() || !self.agent_failures.is_empty()
    }

    pub fn collector_count(&self) -> usize {
        self.collector_issues
            .len()
            .saturating_add(usize::from(self.collector_truncated))
    }

    pub fn agent_failure_count(&self) -> usize {
        self.agent_failures
            .len()
            .saturating_add(usize::from(self.agent_truncated))
    }

    pub fn coverage_limited(&self) -> bool {
        self.coverage != HealthCoverage::BoundedComplete
            || self.freshness.is_incomplete()
            || self.collector_truncated
            || self.agent_truncated
    }

    pub fn status(&self) -> HealthStatus {
        if self.has_attention() {
            HealthStatus::NeedsAttention
        } else if self.coverage == HealthCoverage::Unknown || !self.freshness.saved_history {
            HealthStatus::CoverageUnknown
        } else if self.coverage_limited() {
            HealthStatus::CoverageLimited
        } else {
            HealthStatus::CoveredOnPage
        }
    }

    /// Compact strip copy. Always carries the bounded-saved-history qualifier
    /// and never renders a blanket all-clear.
    pub fn strip_summary(&self) -> String {
        let mut parts = vec![self.status().label().to_owned()];
        if self.collector_count() > 0 {
            parts.push(format!("Collector {}", self.collector_count()));
        }
        if self.agent_failure_count() > 0 {
            parts.push(format!("Agent failed {}", self.agent_failure_count()));
        }
        if self.freshness.saved_history {
            parts.push("Saved history".into());
        } else {
            parts.push("No saved history".into());
        }
        if self.freshness.page_truncated {
            parts.push("Page limited".into());
        }
        if self.freshness.backfill_limited {
            parts.push("Backfill cap".into());
        }
        if self.freshness.collection_truncated || self.freshness.collector_delayed {
            parts.push("Collection limited".into());
        }
        if self.status() == HealthStatus::CoveredOnPage {
            parts.push("bounded page only".into());
        }
        parts.join(" · ")
    }

    /// At most one recovery action is exposed for the whole health surface.
    pub fn recovery_action(&self) -> Option<RecoveryAction> {
        if let Some(issue) = self
            .collector_issues
            .iter()
            .min_by_key(|issue| issue.condition.priority())
        {
            return Some(issue.condition.action());
        }
        if !self.agent_failures.is_empty() || self.agent_truncated {
            return Some(AgentFailureKind::Failed.action());
        }
        if self.coverage_limited() {
            if self.freshness.page_truncated || self.freshness.backfill_limited {
                return Some(CollectorCondition::SavedHistory.action());
            }
            return Some(RecoveryAction {
                kind: RecoveryActionKind::RefreshBoundedHistory,
                label: "Reload saved history; collection bounds stay explicit",
            });
        }
        None
    }
}

/// Safe originating task label captured when diagnostics detail opens.
/// Path-like or control-containing values are never displayed; they collapse
/// to an explicit generic task label.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelOrigin {
    task: String,
}

impl ModelOrigin {
    pub fn new(task: impl Into<String>) -> Self {
        let raw = task.into();
        let trimmed = raw.trim();
        let safe = if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.chars().any(char::is_control)
            || trimmed.eq_ignore_ascii_case("Untitled task")
            || trimmed.eq_ignore_ascii_case("Unnamed task")
        {
            RUN_FALLBACK.to_owned()
        } else {
            trimmed.chars().take(80).collect()
        };
        Self { task: safe }
    }

    pub fn task(&self) -> &str {
        &self.task
    }
}

impl Default for ModelOrigin {
    fn default() -> Self {
        Self::new(RUN_FALLBACK)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HealthView {
    #[default]
    Strip,
    Detail,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecisionHealthEvent {
    None,
    OpenDetail,
    ReturnToTask(ModelOrigin),
    CloseDetail,
}

/// State for the Home health strip and its detail view, including captured
/// model origin for returning to the original task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionHealthState {
    model: DecisionHealthModel,
    view: HealthView,
    origin: Option<ModelOrigin>,
    current_origin: Option<ModelOrigin>,
}

impl DecisionHealthState {
    pub fn new(model: DecisionHealthModel) -> Self {
        Self {
            model,
            view: HealthView::Strip,
            origin: None,
            current_origin: None,
        }
    }

    pub fn model(&self) -> &DecisionHealthModel {
        &self.model
    }

    pub fn view(&self) -> HealthView {
        self.view
    }

    pub fn is_detail(&self) -> bool {
        self.view == HealthView::Detail
    }

    /// Track the currently selected Home task while on the strip. Updates
    /// while detail is open never overwrite the captured detail origin.
    pub fn set_model_origin(&mut self, origin: Option<ModelOrigin>) {
        self.current_origin = origin;
    }

    pub fn set_task_origin(&mut self, task: impl Into<String>) {
        self.current_origin = Some(ModelOrigin::new(task));
    }

    pub fn model_origin(&self) -> Option<&ModelOrigin> {
        self.current_origin.as_ref()
    }

    /// Origin captured when detail opened, used to return to the original
    /// task.
    pub fn origin(&self) -> Option<&ModelOrigin> {
        self.origin.as_ref()
    }

    pub fn open_detail(&mut self, origin: ModelOrigin) -> DecisionHealthEvent {
        self.origin = Some(origin.clone());
        self.current_origin = Some(origin);
        self.view = HealthView::Detail;
        DecisionHealthEvent::OpenDetail
    }

    pub fn close_detail(&mut self) -> DecisionHealthEvent {
        if self.view != HealthView::Detail {
            return DecisionHealthEvent::None;
        }
        self.view = HealthView::Strip;
        match self.origin.take() {
            Some(origin) => {
                self.current_origin = Some(origin.clone());
                DecisionHealthEvent::ReturnToTask(origin)
            }
            None => DecisionHealthEvent::CloseDetail,
        }
    }

    pub fn handle_key(&mut self, key: KeyCode) -> DecisionHealthEvent {
        match (self.view, key) {
            (HealthView::Strip, KeyCode::Enter) => {
                self.origin = self.current_origin.clone();
                self.view = HealthView::Detail;
                DecisionHealthEvent::OpenDetail
            }
            (HealthView::Detail, KeyCode::Esc) => self.close_detail(),
            _ => DecisionHealthEvent::None,
        }
    }
}

fn push_wrapped(lines: &mut Vec<Line<'static>>, text: &str, width: usize, style: Style) {
    for part in theme::wrap_cells(text, width) {
        lines.push(Line::styled(part, style));
    }
}

/// Render the compact one-line Home health strip into `area`.
pub fn draw_strip(frame: &mut Frame, area: Rect, state: &DecisionHealthState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let width = usize::from(area.width);
    let model = state.model();
    let text = theme::clip_cells(&format!("Health · {}", model.strip_summary()), width);
    let style = match model.status() {
        HealthStatus::NeedsAttention => theme::status("Needs attention"),
        HealthStatus::CoverageLimited => theme::status("Coverage limited"),
        HealthStatus::CoverageUnknown => theme::status("Coverage unknown"),
        HealthStatus::CoveredOnPage => theme::muted(),
    };
    frame.render_widget(Paragraph::new(Line::styled(text, style)), area);
}

fn detail_lines(state: &DecisionHealthState, width: usize) -> Vec<Line<'static>> {
    let model = state.model();
    let mut lines = Vec::new();
    push_wrapped(&mut lines, model.status().label(), width, heading_style());
    push_wrapped(
        &mut lines,
        &format!("Freshness: {}", model.freshness.freshness_line()),
        width,
        theme::muted(),
    );
    push_wrapped(
        &mut lines,
        &format!("Bounded page: {}", model.freshness.bounds_line()),
        width,
        theme::muted(),
    );

    push_wrapped(&mut lines, "Collector health", width, heading_style());
    if model.collector_issues.is_empty() {
        push_wrapped(
            &mut lines,
            "- No collector conditions recorded on this bounded page",
            width,
            theme::muted(),
        );
    } else {
        for issue in &model.collector_issues {
            let mut text = format!(
                "- {} · {} · {}",
                issue.scope,
                issue.condition.label(),
                issue.detail
            );
            if !issue.affected.is_empty() {
                text.push_str(&format!(" · affected: {}", issue.affected.join(", ")));
            }
            push_wrapped(&mut lines, &text, width, theme::muted());
        }
    }
    if model.collector_truncated {
        push_wrapped(
            &mut lines,
            "- Additional collector conditions omitted at the display bound",
            width,
            theme::muted(),
        );
    }

    push_wrapped(&mut lines, "Agent failures", width, heading_style());
    if model.agent_failures.is_empty() {
        push_wrapped(
            &mut lines,
            "- No agent failures recorded on this bounded page",
            width,
            theme::muted(),
        );
    } else {
        for failure in &model.agent_failures {
            let mut text = format!("- {}", failure.task);
            if let Some(project) = failure.project.as_deref().filter(|p| !p.is_empty()) {
                text.push_str(&format!(" · {project}"));
            }
            text.push_str(&format!(
                " · {} · {}",
                failure.runtime,
                failure.kind.label()
            ));
            push_wrapped(&mut lines, &text, width, theme::muted());
        }
    }
    if model.agent_truncated {
        push_wrapped(
            &mut lines,
            "- Additional agent failures omitted at the display bound",
            width,
            theme::muted(),
        );
    }

    match model.recovery_action() {
        Some(action) => push_wrapped(
            &mut lines,
            &format!("Next: {}", action.label),
            width,
            theme::status("Next"),
        ),
        None => push_wrapped(
            &mut lines,
            "Next: no recovery action on this bounded page",
            width,
            theme::muted(),
        ),
    }
    let back = match state.origin() {
        Some(origin) => format!("Esc back to {}", origin.task()),
        None => "Esc back".to_owned(),
    };
    push_wrapped(&mut lines, &back, width, theme::footer());
    lines
}

/// Render the bounded health diagnostics detail into `area`.
pub fn draw_detail(frame: &mut Frame, area: Rect, state: &DecisionHealthState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let inner_width = usize::from(area.width.saturating_sub(2)).max(1);
    let lines = detail_lines(state, inner_width);
    frame.render_widget(
        Paragraph::new(lines).block(components::pane("Health diagnostics")),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn render<F>(width: u16, height: u16, draw: F) -> String
    where
        F: FnOnce(&mut Frame, Rect),
    {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                draw(frame, area);
            })
            .unwrap();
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

    fn strip(state: &DecisionHealthState, width: u16) -> String {
        flat(&render(width, 2, |frame, area| {
            draw_strip(frame, area, state)
        }))
    }

    fn detail(state: &DecisionHealthState, width: u16, height: u16) -> String {
        flat(&render(width, height, |frame, area| {
            draw_detail(frame, area, state)
        }))
    }

    fn broken_source_and_failed_agent() -> DecisionHealthModel {
        DecisionHealthModel {
            coverage: HealthCoverage::Limited,
            freshness: HealthFreshness {
                saved_history: true,
                page_truncated: true,
                collection_truncated: true,
                backfill_limited: true,
                collector_delayed: true,
                source_error: true,
                observations_loaded: 40,
                observations_scanned: 24,
                sources_reported: 1,
                sources_seen: 2,
                runs_reported: 1,
                runs_seen: 1,
                outside_window: 3,
                outside_cap: 1,
                retained_observations: Some(12),
                receipt_sequence: Some(4),
                ..Default::default()
            },
            collector_issues: vec![CollectorHealthIssue::new(
                CollectorCondition::SourceError,
                "Pi",
                vec!["Checks".into()],
                "source read failed · saved history remains readable",
            )],
            agent_failures: vec![AgentFailureItem::new(
                "Fix checkout retry",
                Some("payments-web".into()),
                "Codex",
            )],
            collector_truncated: false,
            agent_truncated: false,
        }
    }

    #[test]
    fn strip_and_detail_show_collector_trouble_and_agent_failure_independently() {
        let state = DecisionHealthState::new(broken_source_and_failed_agent());
        let strip_text = strip(&state, 160);
        assert!(strip_text.contains("Needs attention"), "{strip_text}");
        assert!(strip_text.contains("Collector 1"), "{strip_text}");
        assert!(strip_text.contains("Agent failed 1"), "{strip_text}");
        assert!(strip_text.contains("Page limited"), "{strip_text}");
        assert!(strip_text.contains("Backfill cap"), "{strip_text}");
        assert!(strip_text.contains("Saved history"), "{strip_text}");

        let detail_text = detail(&state, 220, 36);
        assert!(detail_text.contains("Collector health"), "{detail_text}");
        assert!(
            detail_text.contains("Pi · Source error · source read failed"),
            "{detail_text}"
        );
        assert!(detail_text.contains("Agent failures"), "{detail_text}");
        assert!(
            detail_text.contains("Fix checkout retry · payments-web · Codex · Agent failed"),
            "{detail_text}"
        );
        assert!(detail_text.contains("Saved history"), "{detail_text}");
        assert!(detail_text.contains("Page limited"), "{detail_text}");
        assert!(
            detail_text.contains("Backfill cap · 3 outside window · 1 outside session cap"),
            "{detail_text}"
        );
        assert!(
            detail_text.contains("Loaded page complete for this bounded scan only")
                || detail_text.contains("Page limited"),
            "{detail_text}"
        );
        assert_eq!(detail_text.matches("Next:").count(), 1, "{detail_text}");
        let lower = detail_text.to_ascii_lowercase();
        assert!(!lower.contains("all clear"), "{detail_text}");
        assert!(!lower.contains("healthy"), "{detail_text}");
    }

    #[test]
    fn coverage_unknown_or_limited_never_renders_blanket_clear() {
        let unknown = DecisionHealthState::new(DecisionHealthModel::default());
        let unknown_strip = strip(&unknown, 100);
        assert!(
            unknown_strip.contains("Coverage unknown"),
            "{unknown_strip}"
        );
        assert!(
            unknown_strip.contains("No saved history"),
            "{unknown_strip}"
        );
        let unknown_detail = detail(&unknown, 90, 30);
        assert!(
            unknown_detail.contains("Coverage unknown"),
            "{unknown_detail}"
        );
        assert!(
            unknown_detail.contains("No collector conditions recorded on this bounded page"),
            "{unknown_detail}"
        );
        assert!(
            unknown_detail.contains("No agent failures recorded on this bounded page"),
            "{unknown_detail}"
        );
        assert_eq!(unknown.model().status(), HealthStatus::CoverageUnknown);

        let limited = DecisionHealthState::new(DecisionHealthModel {
            coverage: HealthCoverage::Limited,
            freshness: HealthFreshness {
                saved_history: true,
                page_truncated: true,
                ..Default::default()
            },
            ..Default::default()
        });
        let limited_strip = strip(&limited, 100);
        assert!(
            limited_strip.contains("Coverage limited"),
            "{limited_strip}"
        );
        assert!(limited_strip.contains("Page limited"), "{limited_strip}");
        assert!(limited_strip.contains("Saved history"), "{limited_strip}");
        let limited_detail = detail(&limited, 90, 30);
        assert!(
            limited_detail.contains("Page limited · earlier observations omitted"),
            "{limited_detail}"
        );
        for text in [unknown_strip, unknown_detail, limited_strip, limited_detail] {
            let lower = text.to_ascii_lowercase();
            assert!(!lower.contains("all clear"), "{text}");
            assert!(!lower.contains("currently healthy"), "{text}");
        }
    }

    #[test]
    fn complete_bounded_page_stays_qualified_and_has_no_recovery_action() {
        let state = DecisionHealthState::new(DecisionHealthModel {
            coverage: HealthCoverage::BoundedComplete,
            freshness: HealthFreshness {
                saved_history: true,
                observations_loaded: 5,
                observations_scanned: 5,
                sources_reported: 1,
                sources_seen: 1,
                retained_observations: Some(5),
                receipt_sequence: Some(1),
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(state.model().status(), HealthStatus::CoveredOnPage);
        assert!(state.model().recovery_action().is_none());
        let strip_text = strip(&state, 120);
        assert!(strip_text.contains("Loaded page covered"), "{strip_text}");
        assert!(strip_text.contains("bounded page only"), "{strip_text}");
        assert!(strip_text.contains("Saved history"), "{strip_text}");
        let detail_text = detail(&state, 90, 30);
        assert!(
            detail_text.contains("Loaded page complete for this bounded scan only"),
            "{detail_text}"
        );
        assert!(
            detail_text.contains("Next: no recovery action on this bounded page"),
            "{detail_text}"
        );
        assert!(!detail_text.to_ascii_lowercase().contains("all clear"));
    }

    #[test]
    fn exactly_one_recovery_action_follows_attention_priority() {
        let both = DecisionHealthState::new(broken_source_and_failed_agent());
        let action = both.model().recovery_action().expect("collector action");
        assert_eq!(action.kind, RecoveryActionKind::CheckSource);
        let rendered = detail(&both, 100, 36);
        assert_eq!(rendered.matches("Next:").count(), 1, "{rendered}");
        assert!(
            rendered.contains("Next: Check source status; saved history stays readable"),
            "{rendered}"
        );

        let agent_only = DecisionHealthState::new(DecisionHealthModel {
            coverage: HealthCoverage::BoundedComplete,
            freshness: HealthFreshness {
                saved_history: true,
                ..Default::default()
            },
            agent_failures: vec![AgentFailureItem::new("Fix checkout retry", None, "Codex")],
            ..Default::default()
        });
        assert_eq!(
            agent_only.model().recovery_action().unwrap().kind,
            RecoveryActionKind::InspectFailedTask
        );
        let rendered = detail(&agent_only, 90, 30);
        assert_eq!(rendered.matches("Next:").count(), 1, "{rendered}");
        assert!(rendered.contains("Inspect the failed task"), "{rendered}");
    }

    #[test]
    fn detail_returns_to_captured_original_task_origin() {
        let mut state = DecisionHealthState::new(broken_source_and_failed_agent());
        state.set_task_origin("Checkout review");
        assert_eq!(
            state.handle_key(KeyCode::Enter),
            DecisionHealthEvent::OpenDetail
        );
        assert!(state.is_detail());
        assert_eq!(
            state.origin().map(ModelOrigin::task),
            Some("Checkout review")
        );
        let opened = detail(&state, 90, 30);
        assert!(opened.contains("Esc back to Checkout review"), "{opened}");
        // Simulate a Home selection change while diagnostics detail is open.
        state.set_task_origin("Another task");
        let returned = state.handle_key(KeyCode::Esc);
        assert_eq!(
            returned,
            DecisionHealthEvent::ReturnToTask(ModelOrigin::new("Checkout review"))
        );
        assert!(!state.is_detail());
        assert_eq!(
            state.model_origin().map(ModelOrigin::task),
            Some("Checkout review")
        );
    }

    #[test]
    fn path_like_origin_and_bounds_are_not_exposed() {
        let origin = ModelOrigin::new("/home/operator/private/secret-repo");
        assert_eq!(origin.task(), "Recorded run");
        let mut state = DecisionHealthState::new(DecisionHealthModel::default());
        let event = state.open_detail(origin);
        assert_eq!(event, DecisionHealthEvent::OpenDetail);
        let rendered = detail(&state, 90, 30);
        assert!(!rendered.contains("/home/operator/private"), "{rendered}");
        assert!(rendered.contains("Esc back to Recorded run"), "{rendered}");
        assert_eq!(
            state.handle_key(KeyCode::Esc),
            DecisionHealthEvent::ReturnToTask(ModelOrigin::new("Recorded run"))
        );
    }

    #[test]
    fn narrow_strip_clips_without_panicking_and_truncation_is_explicit() {
        let mut state = DecisionHealthState::new(broken_source_and_failed_agent());
        state.model.collector_truncated = true;
        state.model.agent_truncated = true;
        let narrow = strip(&state, 24);
        assert!(narrow.contains("…"), "{narrow}");
        let rendered = detail(&state, 90, 34);
        assert!(
            rendered.contains("Additional collector conditions omitted at the display bound"),
            "{rendered}"
        );
        assert!(
            rendered.contains("Additional agent failures omitted at the display bound"),
            "{rendered}"
        );
        assert_eq!(state.model().collector_count(), 2);
        assert_eq!(state.model().agent_failure_count(), 2);
    }

    #[test]
    fn failure_item_and_origin_fallbacks_avoid_untitled_task() {
        assert_eq!(ModelOrigin::new("Untitled task").task(), "Recorded run");
        assert_eq!(ModelOrigin::new("Unnamed task").task(), "Recorded run");
        assert_eq!(ModelOrigin::default().task(), "Recorded run");
        let project = AgentFailureItem::new("", Some("storefront".into()), "Pi");
        assert_eq!(project.task, "storefront run");
        let runtime = AgentFailureItem::new("Untitled task", None, "Claude Code");
        assert_eq!(runtime.task, "Claude Code run");
        let bare = AgentFailureItem::new("Untitled task", None, "Unknown runtime");
        assert_eq!(bare.task, "Recorded run");
        for item in [project, runtime, bare] {
            assert!(!item.task.contains("Untitled task"));
        }
    }
}
