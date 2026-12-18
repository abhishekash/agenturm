//! Typed developer work-log model shared by the app projection and the UI.
//!
//! The app (`agenturm-app`) owns evidence selection and semantics; this
//! module owns the display model the Activity screens render. Entries carry
//! typed optional metadata (target, command, directory, exit, MCP server
//! and tool) so filtering and navigation never parse a formatted string
//! back. A missing value is always an explicit "not captured" in the
//! detail lines, never an invented success.

use agenturm_kernel::ObservationPosition;

use crate::workbench::{OperationDetailEntry, OperationDetailKind};

/// The exact agent a work-log page belongs to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkAgent {
    pub source_id: String,
    pub session_id: String,
    /// Human task title when the session projection reported one.
    pub title: Option<String>,
}

impl WorkAgent {
    pub fn new(source_id: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            session_id: session_id.into(),
            title: None,
        }
    }

    /// Short heading for the log, e.g. `Fix checkout validation · Codex`.
    pub fn heading(&self) -> String {
        let source = provider_label(&self.source_id);
        match &self.title {
            Some(title) if !title.trim().is_empty() => format!("{title} · {source}"),
            _ => source,
        }
    }
}

/// Provider display label derived from a source id such as `harness.codex`.
pub fn provider_label(source_id: &str) -> String {
    let tail = source_id
        .strip_prefix("harness.")
        .unwrap_or(source_id)
        .split('.')
        .next()
        .unwrap_or(source_id);
    let mut label = tail.to_owned();
    if let Some(first) = label.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    match label.as_str() {
        "Codex" | "Claude" | "Pi" | "Kiro" | "Opencode" => {
            if label == "Opencode" {
                "OpenCode".into()
            } else {
                label
            }
        }
        _ => label,
    }
}

/// Who performed an action. `Worker` only ever shows the generic label in
/// ordinary rows; the exact worker id is a technical reference (`#`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkActor {
    MainAgent,
    Worker { display_name: String },
}

impl WorkActor {
    pub fn from_worker(worker_id: Option<&str>) -> Self {
        match worker_id {
            Some(worker) => Self::Worker {
                display_name: worker.to_owned(),
            },
            None => Self::MainAgent,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::MainAgent => "Main",
            Self::Worker { .. } => "Worker",
        }
    }

    pub fn worker_id(&self) -> Option<&str> {
        match self {
            Self::MainAgent => None,
            Self::Worker { display_name } => Some(display_name),
        }
    }
}

/// Developer-facing kind of one work-log action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkLogAction {
    UserRequest,
    FileOperation,
    FileEdit,
    Command,
    Check,
    Mcp,
    Delegation,
    Permission,
    PullRequest,
    Lifecycle,
    Diagnostic,
}

impl WorkLogAction {
    pub fn filter(self) -> WorkLogFilterKind {
        match self {
            Self::FileOperation | Self::FileEdit => WorkLogFilterKind::Files,
            Self::Command => WorkLogFilterKind::Commands,
            Self::Check => WorkLogFilterKind::Checks,
            Self::Mcp => WorkLogFilterKind::Mcp,
            Self::UserRequest
            | Self::Delegation
            | Self::Permission
            | Self::PullRequest
            | Self::Lifecycle
            | Self::Diagnostic => WorkLogFilterKind::Other,
        }
    }
}

/// Outcome of one action, kept distinct from the turn lifecycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkLogResult {
    Started,
    Recorded,
    Succeeded,
    Passed,
    Failed,
    Interrupted,
    Completed,
    Denied,
    Unknown,
}

impl WorkLogResult {
    pub fn label(self) -> &'static str {
        match self {
            Self::Started => "Started",
            Self::Recorded => "Recorded",
            Self::Succeeded => "Succeeded",
            Self::Passed => "Passed",
            Self::Failed => "Failed",
            Self::Interrupted => "Interrupted",
            Self::Completed => "Completed",
            Self::Denied => "Denied",
            Self::Unknown => "Unknown",
        }
    }

    pub fn is_error(self) -> bool {
        matches!(self, Self::Failed | Self::Interrupted | Self::Denied)
    }
}

/// Kind filter cycled with `f` in the work log.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WorkLogFilter {
    #[default]
    All,
    Files,
    Commands,
    Checks,
    Mcp,
    Errors,
}

impl WorkLogFilter {
    const ORDER: [Self; 6] = [
        Self::All,
        Self::Files,
        Self::Commands,
        Self::Checks,
        Self::Mcp,
        Self::Errors,
    ];

    pub fn next(self) -> Self {
        let index = Self::ORDER
            .iter()
            .position(|filter| *filter == self)
            .unwrap_or(0);
        Self::ORDER[(index + 1) % Self::ORDER.len()]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Files => "Files",
            Self::Commands => "Commands",
            Self::Checks => "Checks",
            Self::Mcp => "MCP",
            Self::Errors => "Errors",
        }
    }

    pub fn matches(self, entry: &WorkLogEntry) -> bool {
        match self {
            Self::All => true,
            Self::Files => entry.action.filter() == WorkLogFilterKind::Files,
            Self::Commands => entry.action.filter() == WorkLogFilterKind::Commands,
            Self::Checks => entry.action.filter() == WorkLogFilterKind::Checks,
            Self::Mcp => entry.action.filter() == WorkLogFilterKind::Mcp,
            Self::Errors => entry.result.is_error(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkLogFilterKind {
    Files,
    Commands,
    Checks,
    Mcp,
    Other,
}

/// File-edit counts reported by the harness (evidence, not disk proof).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WorkEditCounts {
    pub added: u32,
    pub updated: u32,
    pub deleted: u32,
    pub moved: u32,
}

impl WorkEditCounts {
    pub fn summary(self) -> String {
        let mut parts = Vec::new();
        for (count, label) in [
            (self.added, "added"),
            (self.updated, "updated"),
            (self.deleted, "deleted"),
            (self.moved, "moved"),
        ] {
            if count != 0 {
                parts.push(format!("{count} {label}"));
            }
        }
        if parts.is_empty() {
            "no line counts reported".into()
        } else {
            parts.join(" · ")
        }
    }
}

/// Stable identity of one correlated operation occurrence.
#[derive(Clone, Debug)]
pub struct WorkLogEntryId {
    pub source_id: String,
    pub session_id: String,
    /// `None` means main-agent records only, never "all workers".
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: Option<String>,
    /// Separate selectors: the invocation row and the result row are
    /// distinct retained revisions and must not be conflated.
    pub invocation: ObservationPosition,
    pub result: Option<ObservationPosition>,
}

impl PartialEq for WorkLogEntryId {
    fn eq(&self, other: &Self) -> bool {
        // Selection identity names the same action occurrence across a
        // result arriving, a revision correction or a newer read snapshot.
        // The invocation and result selectors above stay distinct for
        // technical references and copy output.
        self.source_id == other.source_id
            && self.session_id == other.session_id
            && self.worker_id == other.worker_id
            && self.turn_id == other.turn_id
            && self.operation_id == other.operation_id
            && self.invocation.harness_id == other.invocation.harness_id
            && self.invocation.event_id == other.invocation.event_id
    }
}

impl Eq for WorkLogEntryId {}

/// One chronological developer-facing entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkLogEntry {
    pub id: WorkLogEntryId,
    pub observed_at_unix_ns: u64,
    pub actor: WorkActor,
    pub action: WorkLogAction,
    pub result: WorkLogResult,
    /// Developer-facing action text, e.g. `Read src/main.rs`.
    pub label: String,
    /// Typed metadata behind the label. `None` renders as "not captured".
    pub target: Option<String>,
    pub command: Option<String>,
    pub directory: Option<String>,
    pub exit_code: Option<i64>,
    pub mcp_server: Option<String>,
    pub mcp_tool: Option<String>,
    pub check_category: Option<String>,
    pub edit_counts: Option<WorkEditCounts>,
    pub result_reason: Option<String>,
    /// Exact private-detail selector when native proof may exist. Detail
    /// is loaded only through the existing grant/reveal path on demand.
    pub detail: Option<OperationDetailEntry>,
}

impl WorkLogEntry {
    /// Text matched by the `/` page filter: target, command, file, tool,
    /// actor and result, never technical references.
    pub fn filter_text(&self) -> String {
        let mut parts = vec![
            self.label.clone(),
            self.actor.label().to_owned(),
            self.result.label().to_owned(),
        ];
        parts.extend(
            [
                self.target.as_deref(),
                self.command.as_deref(),
                self.directory.as_deref(),
                self.mcp_server.as_deref(),
                self.mcp_tool.as_deref(),
                self.check_category.as_deref(),
                self.result_reason.as_deref(),
            ]
            .into_iter()
            .flatten()
            .map(str::to_owned),
        );
        parts.join(" ")
    }

    /// Copyable developer-facing text for `c`. Private fields are never
    /// included: retained metadata only, references only when shown.
    pub fn copy_text(&self, show_references: bool) -> String {
        let mut lines = vec![format!(
            "{} {} · {} · {}",
            clock_label(self.observed_at_unix_ns),
            self.actor.label(),
            self.label,
            self.result.label()
        )];
        if let Some(reason) = &self.result_reason {
            lines.push(format!("Result detail  {reason}"));
        }
        if self.detail.is_some() {
            lines.push("Private detail  Grant required · C/e/M reveal".into());
        }
        if show_references {
            lines.extend(self.reference_lines());
        }
        lines.join("\n")
    }

    /// Technical source/event/revision/operation references (`#`).
    pub fn reference_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("Source  {}", self.id.source_id),
            format!("Session  {}", self.id.session_id),
        ];
        if let Some(worker) = &self.id.worker_id {
            lines.push(format!("Worker  {worker}"));
        }
        if let Some(turn) = &self.id.turn_id {
            lines.push(format!("Turn  {turn}"));
        }
        if let Some(operation) = &self.id.operation_id {
            lines.push(format!("Operation  {operation}"));
        }
        lines.push(format!(
            "Invocation  {} · revision {}",
            self.id.invocation.event_id, self.id.invocation.revision
        ));
        if let Some(result) = &self.id.result {
            lines.push(format!(
                "Result event  {} · revision {}",
                result.event_id, result.revision
            ));
        }
        lines
    }

    pub fn turn_boundary(&self) -> bool {
        matches!(
            self.action,
            WorkLogAction::UserRequest | WorkLogAction::Lifecycle
        )
    }
}

/// Coverage honesty for one loaded page.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkLogCoverage {
    /// The loaded page is partial; earlier work may exist.
    pub partial: bool,
    /// Worker ids derived from the loaded evidence, in first-seen order.
    /// This may not enumerate every historical worker.
    pub known_workers: Vec<Option<String>>,
}

impl WorkLogCoverage {
    pub fn worker_note(&self) -> &'static str {
        if self.partial {
            "Workers derived from the loaded page · partial coverage, earlier workers may be missing"
        } else {
            "Workers derived from loaded evidence"
        }
    }
}

/// One bounded page of a work log plus its continuations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkLogPage {
    pub agent: WorkAgent,
    pub entries: Vec<WorkLogEntry>,
    pub older: Option<ObservationPosition>,
    pub newer: Option<ObservationPosition>,
    pub coverage: WorkLogCoverage,
}

impl WorkLogPage {
    pub fn workers(&self) -> &[Option<String>] {
        &self.coverage.known_workers
    }
}

/// Event-local HH:MM:SS for the row clock; mirrors the evidence table clock.
pub fn clock_label(observed_at_unix_ns: u64) -> String {
    crate::time_format::clock(observed_at_unix_ns)
}

/// Whether an operation detail may be routed to the grant/reveal path.
/// Worker occurrences are included only with an exact worker selector;
/// private content is still loaded lazily after reveal, never per row.
pub fn detail_available(entry: &WorkLogEntry) -> bool {
    entry.detail.is_some()
}

pub fn detail_kind_label(kind: OperationDetailKind) -> &'static str {
    match kind {
        OperationDetailKind::Mcp => "MCP detail",
        OperationDetailKind::Edit => "Edit detail",
        OperationDetailKind::Command => "Command detail",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ReadSnapshot;

    fn entry(action: WorkLogAction, result: WorkLogResult) -> WorkLogEntry {
        WorkLogEntry {
            id: WorkLogEntryId {
                source_id: "harness.codex".into(),
                session_id: "session-a".into(),
                worker_id: None,
                turn_id: Some("turn-1".into()),
                operation_id: Some("call-1".into()),
                invocation: ObservationPosition {
                    observed_at_unix_ns: 1,
                    harness_id: "harness.codex".into(),
                    event_id: "event-1".into(),
                    revision: 0,
                    snapshot_id: ReadSnapshot::default(),
                },
                result: None,
            },
            observed_at_unix_ns: 1,
            actor: WorkActor::MainAgent,
            action,
            result,
            label: "Edit src/main.rs".into(),
            target: Some("src/main.rs".into()),
            command: None,
            directory: None,
            exit_code: None,
            mcp_server: None,
            mcp_tool: None,
            check_category: None,
            edit_counts: Some(WorkEditCounts {
                added: 12,
                updated: 0,
                deleted: 4,
                moved: 0,
            }),
            result_reason: None,
            detail: None,
        }
    }

    #[test]
    fn filter_cycles_all_kinds_without_changing_agent_scope() {
        let mut filter = WorkLogFilter::All;
        let seen = (0..6)
            .map(|_| {
                let label = filter.label();
                filter = filter.next();
                label
            })
            .collect::<Vec<_>>();
        assert_eq!(
            seen,
            ["All", "Files", "Commands", "Checks", "MCP", "Errors"]
        );
        assert_eq!(filter, WorkLogFilter::All);
    }

    #[test]
    fn kind_filters_match_typed_actions_and_errors() {
        let edit = entry(WorkLogAction::FileEdit, WorkLogResult::Recorded);
        assert!(WorkLogFilter::Files.matches(&edit));
        assert!(!WorkLogFilter::Commands.matches(&edit));

        let failed = entry(WorkLogAction::Command, WorkLogResult::Failed);
        assert!(WorkLogFilter::Commands.matches(&failed));
        assert!(WorkLogFilter::Errors.matches(&failed));

        let passed = entry(WorkLogAction::Check, WorkLogResult::Passed);
        assert!(WorkLogFilter::Checks.matches(&passed));
        assert!(!WorkLogFilter::Errors.matches(&passed));
    }

    #[test]
    fn copy_text_excludes_references_until_toggled() {
        let mut row = entry(WorkLogAction::FileEdit, WorkLogResult::Recorded);
        row.label = "Edit · target not captured · 12 added · 4 deleted".into();
        let plain = row.copy_text(false);
        assert!(plain.contains("Edit · target not captured"));
        assert!(!plain.contains("event-1"));
        assert!(!row.filter_text().contains("event-1"));
        assert!(
            row.copy_text(true)
                .contains("Invocation  event-1 · revision 0")
        );
    }

    fn log_entries() -> Vec<WorkLogEntry> {
        let mut user = entry(WorkLogAction::UserRequest, WorkLogResult::Recorded);
        user.label = "User request · text not captured here".into();
        user.observed_at_unix_ns = 1_000_000_000;
        let mut failed = entry(WorkLogAction::Command, WorkLogResult::Failed);
        failed.label = "Command not captured".into();
        failed.observed_at_unix_ns = 2_000_000_000;
        failed.id.operation_id = Some("call-2".into());
        failed.id.invocation.event_id = "event-2".into();
        let mut worker_edit = entry(WorkLogAction::FileEdit, WorkLogResult::Recorded);
        worker_edit.actor = WorkActor::Worker {
            display_name: "worker-secret-id".into(),
        };
        worker_edit.id.worker_id = Some("worker-secret-id".into());
        worker_edit.label = "Edit · target not captured · 3 added · 2 removed".into();
        worker_edit.observed_at_unix_ns = 3_000_000_000;
        worker_edit.id.operation_id = Some("call-3".into());
        worker_edit.id.invocation.event_id = "event-3".into();
        vec![user, failed, worker_edit]
    }

    fn log_table() -> crate::EvidenceTable {
        use crate::evidence_view::{EvidenceRow, EvidenceSpec};
        let spec = EvidenceSpec {
            title: "Work log",
            inspector: "Selected operation",
            columns: &[("Time", 3), ("Actor", 2), ("Action", 4), ("Result", 2)],
            empty: "No recorded work on this page.",
        };
        let mut table = spec.table(
            log_entries()
                .iter()
                .map(|entry| EvidenceRow {
                    cells: vec![
                        clock_label(entry.observed_at_unix_ns),
                        entry.actor.label().into(),
                        entry.label.clone(),
                        entry.result.label().into(),
                    ],
                    details: vec![agenturm_kernel::MetricRow {
                        label: "Action".into(),
                        value: entry.label.clone(),
                    }],
                })
                .collect(),
        );
        table.work_log = log_entries();
        table.context = vec![agenturm_kernel::MetricRow {
            label: "Work log".into(),
            value: "Agenturm / Work log · Fix checkout · chronological".into(),
        }];
        table
    }

    #[test]
    fn work_log_renders_chronologically_at_wide_and_compact_sizes() {
        use ratatui::{Terminal, backend::TestBackend};
        let table = log_table();
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| table.draw_with_inspector(frame, frame.area(), 0, true))
                .unwrap();
            let text = terminal.backend().to_string();
            for marker in ["00:00:01", "User request", "Main", "Recorded"] {
                assert!(
                    text.contains(marker),
                    "{width}×{height} missing {marker}:\n{text}"
                );
            }
            let user = text.find("User request").expect("user row");
            let command = text.find("Command not").expect("command row");
            assert!(
                user < command,
                "{width}×{height} not chronological:\n{text}"
            );
            // No metric/statistic cells in the reading surface.
            for forbidden in ["tokens", "observations", "credits"] {
                assert!(
                    !text.to_lowercase().contains(forbidden),
                    "{width}×{height} leaked {forbidden}:\n{text}"
                );
            }
            // Exact worker identity is a reference, hidden by default.
            assert!(
                !text.contains("worker-secret-id"),
                "{width}×{height}:\n{text}"
            );
            assert!(
                !text.contains("event-1"),
                "refs leaked at {width}×{height}:\n{text}"
            );
        }
    }

    #[test]
    fn kind_worker_and_reference_controls_filter_the_loaded_page() {
        use agenturm_kernel::{ExtensionId, PaneModel, Snapshot};
        use std::collections::BTreeMap;
        let id = ExtensionId::parse("app.session-activity").unwrap();
        let mut snapshot = Snapshot {
            panes: BTreeMap::from([(
                id.clone(),
                PaneModel {
                    title: "Work log".into(),
                    rows: Vec::new(),
                },
            )]),
            ..Snapshot::default()
        };
        let mut model = crate::UiModel::from_snapshot(snapshot.clone());
        model.evidence.insert(id.clone(), log_table());
        model.set_viewport(120, 32);
        assert!(model.work_log_available());
        assert_eq!(model.evidence_visible().map(<[usize]>::len), None);

        // `f` cycles to Files: only the worker edit remains loaded-visible.
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Files));
        assert_eq!(model.evidence_visible(), Some(&[2][..]));
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Commands));
        assert_eq!(model.evidence_visible(), Some(&[1][..]));
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Checks));
        assert_eq!(model.evidence_visible(), Some(&[][..]));
        for _ in 0..3 {
            model.cycle_work_log_filter();
        }
        assert_eq!(model.evidence_visible(), None);

        // `#` toggles references on the table itself.
        assert_eq!(model.toggle_work_log_references(), Some(true));
        assert!(model.selected_evidence().unwrap().show_references);
        assert_eq!(model.toggle_work_log_references(), Some(false));

        // `W` cycles all -> main only -> the one loaded worker -> all.
        let status = model.cycle_work_log_worker().expect("worker status");
        assert!(status.contains("main agent only"), "{status}");
        assert_eq!(model.evidence_visible(), Some(&[0, 1][..]));
        let status = model.cycle_work_log_worker().expect("worker status");
        assert!(status.contains("one worker"), "{status}");
        assert_eq!(model.evidence_visible(), Some(&[2][..]));
        let status = model.cycle_work_log_worker().expect("worker status");
        assert!(status.contains("all workers"), "{status}");
        assert_eq!(model.evidence_visible(), None);
        let _ = &mut snapshot;
    }

    #[test]
    fn edit_counts_summary_skips_zero_fields() {
        assert_eq!(
            WorkEditCounts {
                added: 12,
                updated: 0,
                deleted: 4,
                moved: 0
            }
            .summary(),
            "12 added · 4 deleted"
        );
        assert_eq!(
            WorkEditCounts::default().summary(),
            "no line counts reported"
        );
    }

    #[test]
    fn v2_g05_refs_reveal_technical_references_only_on_demand() {
        use agenturm_kernel::{ExtensionId, PaneModel, Snapshot};
        use ratatui::{Terminal, backend::TestBackend};
        use std::collections::BTreeMap;
        let id = ExtensionId::parse("app.session-activity").unwrap();
        let snapshot = Snapshot {
            panes: BTreeMap::from([(
                id.clone(),
                PaneModel {
                    title: "Work log".into(),
                    rows: Vec::new(),
                },
            )]),
            ..Snapshot::default()
        };
        let mut model = crate::UiModel::from_snapshot(snapshot);
        let mut table = log_table();
        table.work_log[2].id.result = Some(ObservationPosition {
            observed_at_unix_ns: 4_000_000_000,
            harness_id: "harness.codex".into(),
            event_id: "event-4".into(),
            revision: 0,
            snapshot_id: ReadSnapshot::default(),
        });
        model.evidence.insert(id, table);
        model.set_viewport(120, 40);
        model.scroll = 2;
        let render = |model: &crate::UiModel| {
            let table = model.selected_evidence().expect("work log table");
            let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
            terminal
                .draw(|frame| table.draw_with_inspector(frame, frame.area(), 2, true))
                .unwrap();
            terminal.backend().to_string()
        };
        let hidden = render(&model);
        for secret in ["worker-secret-id", "event-3", "event-4", "call-3"] {
            assert!(
                !hidden.contains(secret),
                "refs hidden by default: {secret}\n{hidden}"
            );
        }
        assert_eq!(model.toggle_work_log_references(), Some(true));
        let shown = render(&model);
        for expected in [
            "worker-secret-id",
            "event-3",
            "event-4",
            "call-3",
            "Turn  turn-1",
        ] {
            assert!(
                shown.contains(expected),
                "missing revealed ref {expected}:\n{shown}"
            );
        }
        assert_eq!(model.toggle_work_log_references(), Some(false));
        let hidden_again = render(&model);
        assert!(!hidden_again.contains("worker-secret-id"));
        assert!(!hidden_again.contains("event-4"));
    }

    #[test]
    fn v2_g05_selection_survives_refresh_and_result_arrival() {
        use agenturm_kernel::{ExtensionId, PaneModel, ReadSnapshot, Snapshot};
        use std::collections::BTreeMap;
        let id = ExtensionId::parse("app.session-activity").unwrap();
        let snapshot = || Snapshot {
            panes: BTreeMap::from([(
                id.clone(),
                PaneModel {
                    title: "Work log".into(),
                    rows: Vec::new(),
                },
            )]),
            ..Snapshot::default()
        };
        let table_for = |entries: Vec<WorkLogEntry>| {
            use crate::evidence_view::{EvidenceRow, EvidenceSpec};
            let spec = EvidenceSpec {
                title: "Work log",
                inspector: "Selected operation",
                columns: &[("Time", 3), ("Actor", 2), ("Action", 4), ("Result", 2)],
                empty: "No recorded work on this page.",
            };
            let mut table = spec.table(
                entries
                    .iter()
                    .map(|entry| EvidenceRow {
                        cells: vec![
                            clock_label(entry.observed_at_unix_ns),
                            entry.actor.label().into(),
                            entry.label.clone(),
                            entry.result.label().into(),
                        ],
                        details: Vec::new(),
                    })
                    .collect(),
            );
            table.work_log = entries;
            table
        };
        let mut user = entry(WorkLogAction::UserRequest, WorkLogResult::Recorded);
        user.label = "User request · text not captured here".into();
        user.observed_at_unix_ns = 1_000_000_000;
        user.id.invocation.event_id = "event-user".into();
        let mut started = entry(WorkLogAction::Command, WorkLogResult::Started);
        started.label = "Command not captured".into();
        started.observed_at_unix_ns = 2_000_000_000;
        started.id.invocation.event_id = "event-start".into();
        started.id.result = None;
        started.id.operation_id = Some("call-live".into());
        started.id.worker_id = Some("worker-a".into());
        started.id.turn_id = Some("turn-1".into());
        started.id.source_id = "harness.codex".into();
        started.id.session_id = "session-a".into();
        started.id.invocation.harness_id = "harness.codex".into();

        let mut previous = crate::UiModel::from_snapshot(snapshot());
        previous
            .evidence
            .insert(id.clone(), table_for(vec![user.clone(), started.clone()]));
        previous.set_viewport(120, 40);
        previous.scroll = 1;

        let mut older = entry(WorkLogAction::Lifecycle, WorkLogResult::Recorded);
        older.label = "Turn paused".into();
        older.observed_at_unix_ns = 500_000_000;
        older.id.invocation.event_id = "event-pause".into();
        let mut finished = started.clone();
        finished.result = WorkLogResult::Succeeded;
        finished.id.result = Some(ObservationPosition {
            observed_at_unix_ns: 3_000_000_000,
            harness_id: "harness.codex".into(),
            event_id: "event-finish".into(),
            revision: 0,
            snapshot_id: ReadSnapshot::from(2),
        });
        finished.id.invocation.snapshot_id = ReadSnapshot::from(2);
        let mut next = crate::UiModel::from_snapshot(snapshot());
        next.evidence
            .insert(id, table_for(vec![older, user, finished]));
        next.set_viewport(120, 40);
        next.inherit_evidence_filters(&previous);
        assert_eq!(next.evidence_actual_row(), Some(2));
        let selected = &next.selected_evidence().unwrap().work_log[2];
        assert_eq!(selected.id.invocation.event_id, "event-start");
        assert_eq!(
            selected
                .id
                .result
                .as_ref()
                .map(|result| result.event_id.as_str()),
            Some("event-finish")
        );
    }
}
