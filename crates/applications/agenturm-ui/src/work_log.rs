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
    /// The exact Activity filter that isolates this action kind.
    pub fn is_change(self) -> bool {
        matches!(self, Self::FileEdit)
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

/// Kind filter cycled with `f` in the work log. Each filter isolates one
/// decision on the loaded page without reloading history.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WorkLogFilter {
    #[default]
    All,
    Changes,
    Commands,
    Failures,
    Requests,
}

impl WorkLogFilter {
    pub const ORDER: [Self; 5] = [
        Self::All,
        Self::Changes,
        Self::Commands,
        Self::Failures,
        Self::Requests,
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
            Self::Changes => "Changes",
            Self::Commands => "Commands",
            Self::Failures => "Failures",
            Self::Requests => "Requests",
        }
    }

    pub fn matches(self, entry: &WorkLogEntry) -> bool {
        match self {
            Self::All => true,
            Self::Changes => entry.action.is_change(),
            Self::Commands => {
                entry.action == WorkLogAction::Command
                    || (entry.action == WorkLogAction::Check
                        && entry
                            .operation
                            .as_deref()
                            .is_some_and(|operation| !operation.trim().is_empty()))
            }
            Self::Failures => entry.result.is_error(),
            Self::Requests => matches!(
                entry.action,
                WorkLogAction::UserRequest | WorkLogAction::Permission
            ),
        }
    }

    /// Indices of the loaded rows this filter keeps, without touching history.
    pub fn visible_indices(self, entries: &[WorkLogEntry]) -> Vec<usize> {
        entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| self.matches(entry).then_some(index))
            .collect()
    }

    /// Specific empty state for a filter that hides every loaded row: it
    /// names the remedy (clear) instead of suggesting row selection.
    pub fn empty_message(self) -> String {
        if self == Self::All {
            "No recorded work on this page.".into()
        } else {
            format!(
                "No {} on this page · f clear filter",
                self.label().to_lowercase()
            )
        }
    }
}

/// Pure cursor and filter state over one already-loaded work-log page. Selection is
/// tracked by [`WorkLogEntryId`], never by a raw row index, so a result
/// arriving, a filter narrowing the list or clearing it again keeps the
/// cursor on the same action. No method reloads history.
#[derive(Clone, Debug, Default)]
pub struct WorkLogFilterState {
    filter: WorkLogFilter,
    selected: Option<WorkLogEntryId>,
    anchor: usize,
}

impl WorkLogFilterState {
    pub fn filter(&self) -> WorkLogFilter {
        self.filter
    }

    pub fn is_filtered(&self) -> bool {
        self.filter != WorkLogFilter::All
    }

    pub fn select(&mut self, entries: &[WorkLogEntry], row: usize) {
        self.anchor = row;
        self.selected = entries.get(row).map(|entry| entry.id.clone());
    }

    pub fn cycle(&mut self, entries: &[WorkLogEntry]) -> WorkLogFilter {
        self.set_filter(entries, self.filter.next())
    }

    pub fn clear(&mut self, entries: &[WorkLogEntry]) -> WorkLogFilter {
        self.set_filter(entries, WorkLogFilter::All)
    }

    pub fn set_filter(&mut self, entries: &[WorkLogEntry], filter: WorkLogFilter) -> WorkLogFilter {
        self.filter = filter;
        let visible = filter.visible_indices(entries);
        if let Some(position) = self.selected_visible_position(entries, &visible) {
            self.anchor = position;
        } else {
            self.anchor = self.anchor.min(visible.len().saturating_sub(1));
        }
        filter
    }

    pub fn visible(&self, entries: &[WorkLogEntry]) -> Vec<usize> {
        self.filter.visible_indices(entries)
    }

    /// Position of the identity-selected row inside the visible list, if the
    /// active filter still shows it.
    pub fn selected_visible_position(
        &self,
        entries: &[WorkLogEntry],
        visible: &[usize],
    ) -> Option<usize> {
        let id = self.selected.as_ref()?;
        let actual = entries.iter().position(|entry| &entry.id == id)?;
        visible.iter().position(|index| *index == actual)
    }

    /// Cursor position for draw/keys: the selected identity when visible,
    /// otherwise the clamped previous position.
    pub fn cursor(&self, entries: &[WorkLogEntry]) -> Option<usize> {
        let visible = self.visible(entries);
        if visible.is_empty() {
            return None;
        }
        Some(
            self.selected_visible_position(entries, &visible)
                .unwrap_or_else(|| self.anchor.min(visible.len() - 1)),
        )
    }

    pub fn selected_entry<'a>(&self, entries: &'a [WorkLogEntry]) -> Option<&'a WorkLogEntry> {
        let visible = self.visible(entries);
        let position = self.cursor(entries)?;
        entries.get(*visible.get(position)?)
    }

    pub fn selected_id(&self) -> Option<&WorkLogEntryId> {
        self.selected.as_ref()
    }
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

/// A contiguous run of indistinguishable confirmed successes that share one
/// exact source/session/worker/turn scope and no intervening boundary.
/// Individual records are preserved exactly for expansion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkLogGroup {
    pub count: usize,
    pub first_observed_at_unix_ns: u64,
    pub last_observed_at_unix_ns: u64,
    pub records: Vec<WorkLogEntry>,
}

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
    /// Permitted bounded operation name derived from typed evidence, e.g.
    /// `pytest`, `cargo build` or `edit`. `None` falls back to generic labels.
    pub operation: Option<String>,
    /// Harness-reported file count for a reported file change. Never proof of
    /// a persisted write.
    pub reported_files: Option<u32>,
    /// Present only on a collapsed group row; `records` holds the exact
    /// individual entries in chronological order.
    pub group: Option<WorkLogGroup>,
    /// Typed metadata behind the label. `None` renders as "not captured".
    pub target: Option<String>,
    pub command: Option<String>,
    pub directory: Option<String>,
    pub exit_code: Option<i64>,
    /// Derived only from recorded start/finish evidence or a typed duration.
    pub duration_ns: Option<u64>,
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
    pub fn is_grouped(&self) -> bool {
        self.group.as_ref().is_some_and(|group| group.count > 1)
    }

    pub fn group_count(&self) -> usize {
        self.group.as_ref().map_or(1, |group| group.count)
    }

    /// First/last clock label for a grouped row; ordinary rows show one time.
    pub fn time_label(&self) -> String {
        match &self.group {
            Some(group) if group.count > 1 => format!(
                "{}–{}",
                clock_label(group.first_observed_at_unix_ns),
                clock_label(group.last_observed_at_unix_ns)
            ),
            _ => clock_label(self.observed_at_unix_ns),
        }
    }

    /// Exact individual records behind a group row, in chronological order.
    pub fn group_records(&self) -> &[WorkLogEntry] {
        self.group
            .as_ref()
            .map_or(&[], |group| group.records.as_slice())
    }

    /// Text matched by the `/` page filter: target, command, file, tool,
    /// actor and result, never technical references.
    pub fn filter_text(&self) -> String {
        let mut parts = vec![
            self.label.clone(),
            self.actor.label().to_owned(),
            self.result.label().to_owned(),
        ];
        // Private command text and directory are deliberately excluded:
        // a local filter must never become an oracle for hidden arguments.
        parts.extend(
            [
                self.operation.as_deref(),
                self.target.as_deref(),
                self.mcp_server.as_deref(),
                self.mcp_tool.as_deref(),
                self.check_category.as_deref(),
                self.result_reason.as_deref(),
            ]
            .into_iter()
            .flatten()
            .map(str::to_owned),
        );
        if let Some(group) = &self.group {
            parts.extend(
                group
                    .records
                    .iter()
                    .flat_map(|record| {
                        [
                            record.operation.clone(),
                            Some(record.action_label()),
                            Some(clock_label(record.observed_at_unix_ns)),
                        ]
                    })
                    .flatten(),
            );
        }
        parts.join(" ")
    }

    /// Permitted command label shown on a Command row and in its detail. The
    /// label is a closed category or an authorized permitted name; raw
    /// arguments are never stored here.
    pub fn permitted_command_label(&self) -> &str {
        &self.label
    }

    /// Typed action label shared by the table cell, state summary and detail
    /// model so every surface names the same action.
    pub fn action_label(&self) -> String {
        if let Some(group) = &self.group
            && group.count > 1
        {
            let base = group.records.first().map_or_else(
                || self.single_action_label(),
                WorkLogEntry::single_action_label,
            );
            return format!("{}× {base}", group.count);
        }
        self.single_action_label()
    }

    fn single_action_label(&self) -> String {
        match self.action {
            WorkLogAction::UserRequest => "User request".into(),
            WorkLogAction::Command => self
                .operation
                .clone()
                .unwrap_or_else(|| "Shell command".into()),
            WorkLogAction::FileOperation => self
                .operation
                .clone()
                .unwrap_or_else(|| "File operation".into()),
            WorkLogAction::FileEdit => self.operation.clone().unwrap_or_else(|| {
                self.edit_counts.map_or_else(
                    || self.label.clone(),
                    |counts| format!("Edit · {}", counts.summary()),
                )
            }),
            WorkLogAction::Check => self.operation.clone().unwrap_or_else(|| {
                self.check_category
                    .as_ref()
                    .map_or_else(|| "Check".into(), |category| format!("Check · {category}"))
            }),
            _ => self.label.clone(),
        }
    }

    /// Whether this row records an action outcome (not a user prompt boundary
    /// or lifecycle bookkeeping). Used to pick the latest meaningful action
    /// for "what happened last?".
    pub fn is_action_outcome(&self) -> bool {
        !matches!(
            self.action,
            WorkLogAction::UserRequest | WorkLogAction::Lifecycle
        )
    }

    /// Whether this row is a failed operation with retained failure metadata
    /// reachable from the Activity. Denied permission decisions and generic
    /// diagnostics keep their own routes instead of offering a dead jump.
    pub fn failure_evidence_available(&self) -> bool {
        self.result.is_error()
            && matches!(
                self.action,
                WorkLogAction::Command
                    | WorkLogAction::Check
                    | WorkLogAction::FileEdit
                    | WorkLogAction::FileOperation
                    | WorkLogAction::Mcp
            )
    }

    pub fn failure_evidence_hint(&self) -> Option<&'static str> {
        self.failure_evidence_available()
            .then_some("N failure evidence")
    }

    /// Recorded duration rendered only when a duration is actually retained.
    pub fn duration_label(&self) -> Option<String> {
        self.duration_ns.map(format_duration)
    }

    /// Relevant exit code when the evidence retained one. Absence stays
    /// absent instead of printing "Unreported" or zero.
    pub fn exit_code_label(&self) -> Option<String> {
        self.exit_code.map(|code| format!("exit {code}"))
    }

    /// Whether Enter can read a recorded result for this action. Command and
    /// MCP detail stay behind the existing grant/reveal path.
    pub fn detail_hint(&self) -> Option<&'static str> {
        let detail = self.detail.as_ref()?;
        Some(match detail.kind {
            OperationDetailKind::Command => "Enter reads permitted output",
            OperationDetailKind::Edit => "Enter reads permitted edit detail",
            OperationDetailKind::Mcp => "Enter reads permitted MCP detail",
        })
    }

    /// Exact retained command selector for the permitted output reader. Only
    /// a Command entry with a Command detail offers this path; the selector
    /// keeps failed and retry occurrences distinct.
    pub fn command_reveal(&self) -> Option<&OperationDetailEntry> {
        if self.action != WorkLogAction::Command {
            return None;
        }
        self.detail
            .as_ref()
            .filter(|detail| detail.kind == OperationDetailKind::Command)
    }

    /// Authorized target path when retained. File operations/edits without a
    /// retained target keep an explicit honest absence; no path is invented.
    pub fn target_field(&self) -> Option<WorkLogDetailField> {
        match self.action {
            WorkLogAction::FileEdit | WorkLogAction::FileOperation => Some(WorkLogDetailField {
                label: "Target",
                value: self.target.clone().unwrap_or_else(|| "Not recorded".into()),
            }),
            WorkLogAction::Check => None,
            _ => self.target.as_ref().map(|target| WorkLogDetailField {
                label: "Target",
                value: target.clone(),
            }),
        }
    }

    /// Conditional fields that prove a Command action beyond the table row:
    /// permitted label/outcome are already in the row; duration, exit code and
    /// permitted output availability are added only when retained. Private
    /// arguments/directories never appear here.
    pub fn command_detail_fields(&self) -> Vec<WorkLogDetailField> {
        if self.action != WorkLogAction::Command {
            return Vec::new();
        }
        let mut fields = vec![WorkLogDetailField {
            label: "Command",
            value: self.permitted_command_label().to_owned(),
        }];
        if let Some(duration) = self.duration_label() {
            fields.push(WorkLogDetailField {
                label: "Duration",
                value: duration,
            });
        }
        if let Some(code) = self.exit_code {
            fields.push(WorkLogDetailField {
                label: "Exit code",
                value: code.to_string(),
            });
        }
        fields.push(self.output_field());
        fields
    }

    /// Output state for a Command entry. A retained detail offers the
    /// permitted reader; absence is stated without advertising a dead key.
    pub fn output_field(&self) -> WorkLogDetailField {
        match self.command_reveal() {
            Some(_) => WorkLogDetailField {
                label: "Output",
                value: "Enter reads permitted output · grant required".into(),
            },
            None => WorkLogDetailField {
                label: "Output",
                value: "Not retained for this source".into(),
            },
        }
    }

    /// Focused evidence fields for the expanded detail view (705): target,
    /// conditional command proof, and material verification uncertainty.
    /// Table cells (time/action/result) are not repeated.
    pub fn detail_fields(&self) -> Vec<WorkLogDetailField> {
        let mut fields = Vec::new();
        if let Some(group) = &self.group
            && group.count > 1
        {
            fields.push(WorkLogDetailField {
                label: "First",
                value: clock_label(group.first_observed_at_unix_ns),
            });
            fields.push(WorkLogDetailField {
                label: "Last",
                value: clock_label(group.last_observed_at_unix_ns),
            });
            if self.action == WorkLogAction::FileEdit {
                fields.push(WorkLogDetailField {
                    label: "Verification",
                    value: "Harness-reported counts · disk contents not checked".into(),
                });
            }
            for (index, record) in group.records.iter().enumerate() {
                fields.push(WorkLogDetailField {
                    label: "Record",
                    value: format!(
                        "{} · {} · {} · {}",
                        index + 1,
                        clock_label(record.observed_at_unix_ns),
                        record.action_label(),
                        record.result.label()
                    ),
                });
            }
            return fields;
        }
        if let Some(target) = self.target_field() {
            fields.push(target);
        }
        if self.action == WorkLogAction::Command {
            fields.extend(self.command_detail_fields());
        } else {
            if let Some(duration) = self.duration_label() {
                fields.push(WorkLogDetailField {
                    label: "Duration",
                    value: duration,
                });
            }
            if let Some(code) = self.exit_code {
                fields.push(WorkLogDetailField {
                    label: "Exit code",
                    value: code.to_string(),
                });
            }
        }
        if let WorkLogAction::FileEdit = self.action {
            fields.push(WorkLogDetailField {
                label: "Verification",
                value: "Harness-reported counts · disk contents not checked".into(),
            });
        }
        fields
    }

    /// Exact proof lines for operation/event/revision references. Only shown
    /// when technical references are toggled on.
    pub fn proof_lines(&self, show_references: bool) -> Vec<String> {
        if show_references {
            self.reference_lines()
        } else {
            Vec::new()
        }
    }

    /// Copyable developer-facing text for `c`. Private fields are never
    /// included: retained metadata only, references only when shown.
    pub fn copy_text(&self, show_references: bool) -> String {
        let mut lines = vec![format!(
            "{} {} · {} · {}",
            self.time_label(),
            self.actor.label(),
            self.label,
            self.result.label()
        )];
        if let Some(reason) = &self.result_reason {
            lines.push(format!("Result detail  {reason}"));
        }
        if let Some(duration) = self.duration_label() {
            lines.push(format!("Duration  {duration}"));
        }
        if let Some(exit) = self.exit_code_label() {
            lines.push(format!("Exit code  {exit}"));
        }
        if let Some(hint) = self.detail_hint() {
            lines.push(format!("Private detail  {hint} · grant required"));
        }
        if show_references {
            lines.extend(self.reference_lines());
        }
        lines.join("\n")
    }

    /// Technical source/event/revision/operation references (`#`).
    pub fn reference_lines(&self) -> Vec<String> {
        if let Some(group) = &self.group
            && group.count > 1
        {
            return group
                .records
                .iter()
                .flat_map(WorkLogEntry::single_reference_lines)
                .collect();
        }
        self.single_reference_lines()
    }

    fn single_reference_lines(&self) -> Vec<String> {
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

/// One conditional expanded-detail field (705). Values are display-safe
/// metadata; private payload text never enters this model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkLogDetailField {
    pub label: &'static str,
    pub value: String,
}

/// Concise answer to "what happened last?" for one loaded work-log page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkLogStateSummary {
    pub entry_id: WorkLogEntryId,
    pub time: String,
    pub actor: Option<String>,
    pub action: String,
    pub result: WorkLogResult,
}

impl WorkLogStateSummary {
    /// One compact line: time, actor only in mixed scopes, action and outcome.
    pub fn line(&self) -> String {
        match &self.actor {
            Some(actor) => format!(
                "{} · {actor} · {} · {}",
                self.time,
                self.action,
                self.result.label()
            ),
            None => format!("{} · {} · {}", self.time, self.action, self.result.label()),
        }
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

    /// Mixing sources or workers is the only condition that adds an actor to
    /// a summary line; single-scope pages never repeat a role marker.
    pub fn has_mixed_scopes(&self) -> bool {
        let mut actors: Vec<(&str, Option<&str>)> = Vec::new();
        for entry in &self.entries {
            let key = (entry.id.source_id.as_str(), entry.id.worker_id.as_deref());
            if !actors.contains(&key) {
                actors.push(key);
            }
        }
        actors.len() > 1
    }

    /// The latest loaded meaningful action/outcome, ignoring prompt boundaries
    /// and (already excluded) lifecycle/discovery bookkeeping. Falls back to
    /// the latest row when the page only contains requests.
    pub fn latest_action(&self) -> Option<&WorkLogEntry> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.is_action_outcome())
            .or_else(|| self.entries.last())
    }

    /// Latest loaded row, used as the default selection when opening Activity.
    pub fn latest_entry(&self) -> Option<&WorkLogEntry> {
        self.entries.last()
    }

    /// Concise state summary for the latest meaningful action/outcome; `None`
    /// when the page has no recorded actions (bookkeeping-only page).
    pub fn state_summary(&self) -> Option<WorkLogStateSummary> {
        let entry = self.latest_action()?;
        let mixed = self.has_mixed_scopes();
        let time = entry.group.as_ref().map_or_else(
            || clock_label(entry.observed_at_unix_ns),
            |group| clock_label(group.last_observed_at_unix_ns),
        );
        Some(WorkLogStateSummary {
            entry_id: entry.id.clone(),
            time,
            actor: mixed.then(|| entry.actor.label().to_owned()),
            action: entry.action_label(),
            result: entry.result,
        })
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

/// Compact human duration for retained timing evidence.
pub fn format_duration(duration_ns: u64) -> String {
    let millis = duration_ns / 1_000_000;
    let nanos = duration_ns % 1_000_000;
    if millis >= 60_000 {
        let minutes = millis / 60_000;
        let seconds = (millis % 60_000) / 1000;
        return format!("{minutes}m {seconds}s");
    }
    if millis >= 1000 {
        if millis.is_multiple_of(1000) {
            return format!("{} s", millis / 1000);
        }
        return format!("{}.{} s", millis / 1000, (millis % 1000) / 100);
    }
    if nanos == 0 {
        return format!("{millis} ms");
    }
    let fraction = format!("{nanos:06}");
    format!("{millis}.{} ms", fraction.trim_end_matches('0'))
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
            operation: None,
            reported_files: None,
            group: None,
            target: Some("src/main.rs".into()),
            command: None,
            directory: None,
            exit_code: None,
            duration_ns: None,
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

    fn check_entry(observed_at_unix_ns: u64, event: &str, operation_id: &str) -> WorkLogEntry {
        let mut check = entry(WorkLogAction::Check, WorkLogResult::Passed);
        check.label = "pytest · passed".into();
        check.operation = Some("pytest".into());
        check.check_category = Some("test".into());
        check.target = Some("test".into());
        check.edit_counts = None;
        check.observed_at_unix_ns = observed_at_unix_ns;
        check.id.operation_id = Some(operation_id.into());
        check.id.invocation.observed_at_unix_ns = observed_at_unix_ns;
        check.id.invocation.event_id = event.into();
        check
    }

    fn group_records(records: Vec<WorkLogEntry>) -> WorkLogEntry {
        let count = records.len();
        let first = records.first().expect("group has records").clone();
        let first_time = first.observed_at_unix_ns;
        let last_time = records
            .last()
            .map_or(first_time, |record| record.observed_at_unix_ns);
        let mut grouped = first;
        grouped.label = format!("{count}× {}", grouped.label);
        grouped.duration_ns = None;
        grouped.exit_code = None;
        grouped.detail = None;
        grouped.group = Some(WorkLogGroup {
            count,
            first_observed_at_unix_ns: first_time,
            last_observed_at_unix_ns: last_time,
            records,
        });
        grouped
    }

    #[test]
    fn filter_cycles_all_planned_kinds_without_changing_agent_scope() {
        let mut filter = WorkLogFilter::All;
        let seen = (0..5)
            .map(|_| {
                let label = filter.label();
                filter = filter.next();
                label
            })
            .collect::<Vec<_>>();
        assert_eq!(seen, ["All", "Changes", "Commands", "Failures", "Requests"]);
        assert_eq!(filter, WorkLogFilter::All);
    }

    #[test]
    fn filter_matches_changes_commands_failures_and_requests() {
        let edit = entry(WorkLogAction::FileEdit, WorkLogResult::Recorded);
        assert!(WorkLogFilter::Changes.matches(&edit));
        assert!(!WorkLogFilter::Commands.matches(&edit));
        assert!(!WorkLogFilter::Failures.matches(&edit));

        let failed = entry(WorkLogAction::Command, WorkLogResult::Failed);
        assert!(WorkLogFilter::Commands.matches(&failed));
        assert!(WorkLogFilter::Failures.matches(&failed));

        let passed = entry(WorkLogAction::Check, WorkLogResult::Passed);
        assert!(!WorkLogFilter::Changes.matches(&passed));
        assert!(!WorkLogFilter::Failures.matches(&passed));
        assert!(!WorkLogFilter::Commands.matches(&passed));
        // A permitted command operation behind a shell check stays reachable
        // through the Commands filter; an old generic check stays a check.
        let mut command_check = passed.clone();
        command_check.operation = Some("pytest".into());
        assert!(WorkLogFilter::Commands.matches(&command_check));

        let file_op = entry(WorkLogAction::FileOperation, WorkLogResult::Succeeded);
        assert!(!WorkLogFilter::Changes.matches(&file_op));

        let request = entry(WorkLogAction::UserRequest, WorkLogResult::Recorded);
        assert!(WorkLogFilter::Requests.matches(&request));
        let approval = entry(WorkLogAction::Permission, WorkLogResult::Started);
        assert!(WorkLogFilter::Requests.matches(&approval));

        let mcp = entry(WorkLogAction::Mcp, WorkLogResult::Failed);
        assert!(WorkLogFilter::Failures.matches(&mcp));
        assert!(!WorkLogFilter::Changes.matches(&mcp));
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
            title: "Activity",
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
            label: "Activity".into(),
            value: "Agenturm / Activity · Fix checkout · chronological".into(),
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
                    title: "Activity".into(),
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

        // `f` cycles to Changes: only the worker edit remains loaded-visible.
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Changes));
        assert_eq!(model.evidence_visible(), Some(&[2][..]));
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Commands));
        assert_eq!(model.evidence_visible(), Some(&[1][..]));
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Failures));
        assert_eq!(model.evidence_visible(), Some(&[1][..]));
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Requests));
        assert_eq!(model.evidence_visible(), Some(&[0][..]));
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::All));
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
                    title: "Activity".into(),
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
                    title: "Activity".into(),
                    rows: Vec::new(),
                },
            )]),
            ..Snapshot::default()
        };
        let table_for = |entries: Vec<WorkLogEntry>| {
            use crate::evidence_view::{EvidenceRow, EvidenceSpec};
            let spec = EvidenceSpec {
                title: "Activity",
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

    #[test]
    fn filter_empty_state_offers_clear_and_clearing_restores_original_row() {
        let mut entries = log_entries();
        entries.remove(1); // user request + reported edit only
        let mut state = WorkLogFilterState::default();
        state.select(&entries, 0);
        assert_eq!(state.filter(), WorkLogFilter::All);
        assert_eq!(state.cursor(&entries), Some(0));

        let mut filter = WorkLogFilter::All;
        for _ in 0..2 {
            filter = state.cycle(&entries);
        }
        assert_eq!(filter, WorkLogFilter::Commands);
        assert!(state.is_filtered());
        assert!(state.visible(&entries).is_empty());
        assert_eq!(state.cursor(&entries), None);
        assert_eq!(
            filter.empty_message(),
            "No commands on this page · f clear filter"
        );
        assert_eq!(
            WorkLogFilter::All.empty_message(),
            "No recorded work on this page."
        );

        state.clear(&entries);
        assert_eq!(state.filter(), WorkLogFilter::All);
        assert_eq!(state.visible(&entries), vec![0, 1]);
        let restored = state.selected_entry(&entries).expect("identity restored");
        assert_eq!(restored.id, entries[0].id);
        assert_eq!(state.cursor(&entries), Some(0));
    }

    #[test]
    fn filter_keeps_cursor_on_identity_not_raw_row_index() {
        let mut entries = log_entries();
        // Two rows share time, label and result but have distinct identities.
        let mut twin = entries[1].clone();
        twin.id.invocation.event_id = "event-twin".into();
        twin.id.operation_id = Some("call-twin".into());
        twin.observed_at_unix_ns = entries[1].observed_at_unix_ns;
        entries.push(twin);
        let mut state = WorkLogFilterState::default();
        state.select(&entries, 3);
        let selected_id = entries[3].id.clone();
        // Narrowing hides other rows but keeps the exact identity selected.
        state.set_filter(&entries, WorkLogFilter::Commands);
        let visible = state.visible(&entries);
        assert_eq!(visible, vec![1, 3]);
        let position = state
            .selected_visible_position(&entries, &visible)
            .expect("selected identity stays visible");
        assert_eq!(visible[position], 3);
        assert_eq!(state.selected_entry(&entries).unwrap().id, selected_id);
        // Widening restores the same identity rather than index 1.
        state.clear(&entries);
        assert_eq!(state.selected_entry(&entries).unwrap().id, selected_id);
        assert_eq!(state.cursor(&entries), Some(3));
    }

    #[test]
    fn actions_command_detail_shows_permitted_fields_and_hides_private_arguments() {
        let mut command = entry(WorkLogAction::Command, WorkLogResult::Failed);
        command.label = "Shell command".into();
        command.command = Some("cargo test --token SECRET_ARGUMENT".into());
        command.directory = Some("/private/worktree".into());
        command.exit_code = Some(1);
        command.duration_ns = Some(1_250_000_000);
        assert_eq!(command.permitted_command_label(), "Shell command");
        assert_eq!(command.duration_label().as_deref(), Some("1.2 s"));
        assert_eq!(command.exit_code_label().as_deref(), Some("exit 1"));
        let copy = command.copy_text(false);
        assert!(copy.contains("Shell command"));
        assert!(copy.contains("Failed"));
        assert!(copy.contains("Duration  1.2 s"));
        assert!(copy.contains("Exit code  exit 1"));
        for hidden in ["SECRET_ARGUMENT", "/private/worktree"] {
            assert!(!copy.contains(hidden));
            assert!(!command.filter_text().contains(hidden));
        }
        // Absent fields stay absent instead of printing filler.
        let mut plain = command.clone();
        plain.exit_code = None;
        plain.duration_ns = None;
        assert_eq!(plain.exit_code_label(), None);
        assert_eq!(plain.duration_label(), None);
    }

    #[test]
    fn detail_failed_command_and_retry_open_distinct_results() {
        let detail = |event: &str, revision: u32| OperationDetailEntry {
            kind: OperationDetailKind::Command,
            source_id: "harness.codex".into(),
            session_id: "session-a".into(),
            worker_id: None,
            turn_id: "turn-1".into(),
            event_id: event.into(),
            revision,
            operation_id: "call-1".into(),
            label: "Shell command".into(),
        };
        let mut failed = entry(WorkLogAction::Command, WorkLogResult::Failed);
        failed.label = "Shell command".into();
        failed.id.invocation.event_id = "codex:gen:1:tool".into();
        failed.detail = Some(detail("codex:gen:1:tool", 0));
        let mut retry = entry(WorkLogAction::Command, WorkLogResult::Succeeded);
        retry.label = "Shell command".into();
        retry.id.invocation.event_id = "codex:gen:2:tool".into();
        retry.detail = Some(detail("codex:gen:2:tool", 1));
        assert_ne!(failed.id, retry.id);
        assert_ne!(failed.detail, retry.detail);
        assert!(detail_available(&failed) && detail_available(&retry));
        assert_eq!(failed.detail_hint(), Some("Enter reads permitted output"));
        assert!(
            failed
                .copy_text(false)
                .contains("Enter reads permitted output")
        );
        assert!(!failed.copy_text(false).contains("codex:gen:1:tool"));
        assert!(failed.copy_text(true).contains("codex:gen:1:tool"));
        assert!(retry.copy_text(true).contains("codex:gen:2:tool"));
    }

    #[test]
    fn actions_rows_have_no_role_suffix_and_keep_duration_conditional() {
        let mut command = entry(WorkLogAction::Command, WorkLogResult::Succeeded);
        command.label = "Shell command".into();
        command.duration_ns = Some(42_000_000);
        command.actor = WorkActor::Worker {
            display_name: "worker-a".into(),
        };
        assert!(command.copy_text(false).contains("Shell command"));
        assert!(command.copy_text(false).contains("Duration  42 ms"));
        // Role labels never get appended into the action label or result.
        assert!(!command.label.contains("Worker"));
        assert!(!command.label.contains("Main"));
        let mut quick = command.clone();
        quick.duration_ns = Some(0);
        assert_eq!(quick.duration_label().as_deref(), Some("0 ms"));
    }

    #[test]
    fn links_keep_identical_time_rows_separate_and_references_exact() {
        let mut first = entry(WorkLogAction::Command, WorkLogResult::Failed);
        first.label = "Shell command".into();
        first.observed_at_unix_ns = 5_000_000_000;
        first.id.invocation.event_id = "codex:gen:1:tool".into();
        let mut second = first.clone();
        second.id.invocation.event_id = "codex:gen:2:tool".into();
        second.id.operation_id = Some("call-2".into());
        assert_ne!(first.id, second.id);
        let entries = vec![first.clone(), second.clone()];
        let state = WorkLogFilterState::default();
        assert_eq!(state.visible(&entries), vec![0, 1]);
        let first_refs = first.reference_lines();
        let second_refs = second.reference_lines();
        assert!(
            first_refs
                .iter()
                .any(|line| line.contains("codex:gen:1:tool"))
        );
        assert!(
            second_refs
                .iter()
                .any(|line| line.contains("codex:gen:2:tool"))
        );
        assert!(!first.copy_text(false).contains("codex:gen:1:tool"));
    }

    fn detail_table(entries: Vec<WorkLogEntry>) -> crate::EvidenceTable {
        let spec = crate::EvidenceSpec {
            title: "Activity",
            inspector: "Selected operation",
            columns: &[("Time", 2), ("Action", 6), ("Result", 2)],
            empty: "No recorded work on this page.",
        };
        let mut table = spec.table(
            entries
                .iter()
                .map(|entry| crate::EvidenceRow {
                    cells: vec![
                        clock_label(entry.observed_at_unix_ns),
                        entry.action_label(),
                        entry.result.label().to_owned(),
                    ],
                    details: entry
                        .detail_fields()
                        .into_iter()
                        .map(|field| agenturm_kernel::MetricRow {
                            label: field.label.into(),
                            value: field.value,
                        })
                        .collect(),
                })
                .collect(),
        );
        table.work_log = entries;
        table
    }

    #[test]
    fn list_latest_meaningful_action_summary_and_compact_failed_edit_pass_viewport() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut failed = entry(WorkLogAction::Check, WorkLogResult::Failed);
        failed.label = "cargo test · failed".into();
        failed.check_category = Some("cargo test".into());
        failed.observed_at_unix_ns = 1_000_000_000;
        let mut edit = entry(WorkLogAction::FileEdit, WorkLogResult::Recorded);
        edit.label = "Edit · 1 reported target".into();
        edit.edit_counts = None;
        edit.observed_at_unix_ns = 2_000_000_000;
        let mut pass = failed.clone();
        pass.result = WorkLogResult::Passed;
        pass.label = "cargo test · passed".into();
        pass.observed_at_unix_ns = 3_000_000_000;
        pass.id.invocation.event_id = "event-pass".into();
        let entries = vec![failed.clone(), edit.clone(), pass.clone()];
        let page = WorkLogPage {
            agent: WorkAgent::new("harness.codex", "session-a"),
            entries: entries.clone(),
            older: None,
            newer: None,
            coverage: WorkLogCoverage::default(),
        };
        assert_eq!(
            page.latest_entry().map(|e| e.id.clone()),
            Some(pass.id.clone())
        );
        let summary = page.state_summary().expect("latest state summary");
        assert_eq!(summary.action, "Check · cargo test");
        assert_eq!(summary.result, WorkLogResult::Passed);
        assert_eq!(summary.line(), "00:00:03 · Check · cargo test · Passed");
        // Single-scope pages have no actor; mixed scope adds it.
        assert!(summary.actor.is_none());
        let mut mixed = page.clone();
        mixed.entries[1].actor = WorkActor::Worker {
            display_name: "worker-a".into(),
        };
        mixed.entries[1].id.worker_id = Some("worker-a".into());
        assert_eq!(
            mixed.state_summary().unwrap().line(),
            "00:00:03 · Main · Check · cargo test · Passed"
        );
        mixed.entries[2].actor = WorkActor::Worker {
            display_name: "worker-a".into(),
        };
        mixed.entries[2].id.worker_id = Some("worker-a".into());
        assert_eq!(
            mixed.state_summary().unwrap().line(),
            "00:00:03 · Worker · Check · cargo test · Passed"
        );
        // Empty/bookkeeping page offers no fabricated summary.
        let empty = WorkLogPage {
            agent: WorkAgent::new("harness.codex", "session-a"),
            entries: Vec::new(),
            older: None,
            newer: None,
            coverage: WorkLogCoverage::default(),
        };
        assert!(empty.state_summary().is_none());
        assert_eq!(
            WorkLogFilter::All.empty_message(),
            "No recorded work on this page."
        );

        // Failed test -> edit -> pass is legible in one 60x18 viewport, in
        // chronological order, selected at the latest outcome.
        let table = detail_table(entries);
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| table.draw_with_inspector(frame, frame.area(), 2, true))
            .unwrap();
        let text = terminal.backend().to_string();
        let failed_at = text.find("Failed").expect("failed row");
        let edit_at = text.find("Edit · 1 reported target").expect("edit row");
        let passed_at = text.find("Passed").expect("passed row");
        assert!(failed_at < edit_at && edit_at < passed_at, "{text}");
        for filler in [
            "Session discovered",
            "Turn started",
            "Turn completed",
            "Lifecycle",
        ] {
            assert!(!text.contains(filler), "{text}");
        }
    }

    #[test]
    fn detail_expansion_shows_target_output_and_proof_and_back_restores_filter_position() {
        use agenturm_kernel::{ExtensionId, PaneModel, ReadSnapshot, Snapshot};
        use std::collections::BTreeMap;
        let mut command = entry(WorkLogAction::Command, WorkLogResult::Failed);
        command.label = "Shell command".into();
        command.observed_at_unix_ns = 1_000_000_000;
        command.duration_ns = Some(2_000_000_000);
        command.exit_code = Some(101);
        command.id.invocation.event_id = "codex:gen:1:tool".into();
        command.id.invocation.revision = 2;
        command.detail = Some(OperationDetailEntry {
            kind: OperationDetailKind::Command,
            source_id: "harness.codex".into(),
            session_id: "session-a".into(),
            worker_id: None,
            turn_id: "turn-1".into(),
            event_id: "codex:gen:1:tool".into(),
            revision: 2,
            operation_id: "call-1".into(),
            label: "Shell command".into(),
        });
        let fields = command.detail_fields();
        assert!(
            fields
                .iter()
                .any(|f| f.label == "Command" && f.value == "Shell command")
        );
        assert!(
            fields
                .iter()
                .any(|f| f.label == "Duration" && f.value == "2 s")
        );
        assert!(
            fields
                .iter()
                .any(|f| f.label == "Exit code" && f.value == "101")
        );
        let output = command.output_field();
        assert_eq!(output.label, "Output");
        assert!(output.value.contains("Enter reads permitted output"));
        assert!(command.proof_lines(false).is_empty());
        let proof = command.proof_lines(true);
        for expected in [
            "Operation  call-1",
            "Invocation  codex:gen:1:tool · revision 2",
        ] {
            assert!(proof.iter().any(|line| line == expected), "{proof:?}");
        }
        // An edit without retained target never invents a path.
        let mut edit = entry(WorkLogAction::FileEdit, WorkLogResult::Recorded);
        edit.label = "Edit · 1 reported target".into();
        edit.edit_counts = None;
        edit.target = None;
        let target = edit.target_field().expect("target absence is stated");
        assert_eq!(target.value, "Not recorded");
        assert!(!target.value.contains('/'));
        // A command without retained detail has no dead Enter reveal.
        let mut plain = command.clone();
        plain.detail = None;
        plain.exit_code = None;
        assert!(plain.command_reveal().is_none());
        assert!(plain.detail_hint().is_none());
        let plain_fields = plain.detail_fields();
        assert!(plain_fields.iter().all(|f| !f.value.contains("Enter")));
        assert!(plain_fields.iter().all(|f| f.label != "Exit code"));

        // Open detail under a filter, then Back restores the same filter and
        // selected row position.
        let id = ExtensionId::parse("app.session-activity").unwrap();
        let snapshot = Snapshot {
            panes: BTreeMap::from([(
                id.clone(),
                PaneModel {
                    title: "Activity".into(),
                    rows: Vec::new(),
                },
            )]),
            ..Snapshot::default()
        };
        let mut model = crate::UiModel::from_snapshot(snapshot);
        let edit_row = entry(WorkLogAction::FileEdit, WorkLogResult::Recorded);
        let table = detail_table(vec![command, edit_row]);
        model.evidence.insert(id, table);
        model.set_viewport(80, 24);
        // Cycle All -> Changes (only the edit row remains visible).
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Changes));
        assert_eq!(model.evidence_visible(), Some(&[1][..]));
        model.scroll = 0;
        assert!(model.evidence_key(crossterm::event::KeyCode::Enter));
        assert!(model.evidence_inspection.is_some());
        assert!(model.evidence_key(crossterm::event::KeyCode::Esc));
        assert!(model.evidence_inspection.is_none());
        assert_eq!(model.evidence_visible(), Some(&[1][..]));
        assert_eq!(model.scroll, 0);
        let selected = model.selected_evidence().unwrap();
        assert_eq!(selected.work_log[1].id.invocation.event_id, "event-1");
        let _ = ReadSnapshot::default();
    }

    #[test]
    fn repeated_success_group_displays_count_time_range_and_expands_exact_records() {
        let group = group_records(vec![
            check_entry(1_000_000_000, "event-check-1", "call-1"),
            check_entry(2_000_000_000, "event-check-2", "call-2"),
            check_entry(3_000_000_000, "event-check-3", "call-3"),
        ]);
        assert!(group.is_grouped());
        assert_eq!(group.group_count(), 3);
        assert_eq!(group.action, WorkLogAction::Check);
        assert_eq!(group.result, WorkLogResult::Passed);
        assert_eq!(group.label, "3× pytest · passed");
        assert_eq!(group.action_label(), "3× pytest");
        assert_eq!(group.time_label(), "00:00:01–00:00:03");
        assert_eq!(
            group
                .group_records()
                .iter()
                .map(|record| record.id.invocation.event_id.as_str())
                .collect::<Vec<_>>(),
            ["event-check-1", "event-check-2", "event-check-3"]
        );
        assert_eq!(
            group
                .group_records()
                .iter()
                .map(|record| record.observed_at_unix_ns)
                .collect::<Vec<_>>(),
            [1_000_000_000, 2_000_000_000, 3_000_000_000]
        );
        let fields = group.detail_fields();
        assert!(
            fields
                .iter()
                .any(|field| field.label == "First" && field.value == "00:00:01")
        );
        assert!(
            fields
                .iter()
                .any(|field| field.label == "Last" && field.value == "00:00:03")
        );
        let records: Vec<_> = fields
            .iter()
            .filter(|field| field.label == "Record")
            .map(|field| field.value.as_str())
            .collect();
        assert_eq!(
            records,
            [
                "1 · 00:00:01 · pytest · Passed",
                "2 · 00:00:02 · pytest · Passed",
                "3 · 00:00:03 · pytest · Passed",
            ]
        );
        let copied = group.copy_text(false);
        assert!(copied.contains("3× pytest · passed"));
        assert!(copied.contains("00:00:01–00:00:03"));
        assert!(!copied.contains("event-check-1"));
        let copied_refs = group.copy_text(true);
        for event in ["event-check-1", "event-check-2", "event-check-3"] {
            assert!(
                copied_refs.contains(&format!("Invocation  {event} · revision 0")),
                "missing ref {event}: {copied_refs}"
            );
        }
        let references = group.reference_lines();
        for event in ["event-check-1", "event-check-2", "event-check-3"] {
            assert!(
                references
                    .iter()
                    .any(|line| line == &format!("Invocation  {event} · revision 0")),
                "{references:?}"
            );
        }
        assert!(group.filter_text().contains("pytest"));
        assert!(group.filter_text().contains("00:00:03"));
        let page = WorkLogPage {
            agent: WorkAgent::new("harness.codex", "session-a"),
            entries: vec![group.clone()],
            older: None,
            newer: None,
            coverage: WorkLogCoverage::default(),
        };
        let summary = page.state_summary().expect("group summary");
        assert_eq!(summary.time, "00:00:03");
        assert_eq!(summary.action, "3× pytest");
        assert_eq!(summary.result, WorkLogResult::Passed);
        assert_eq!(
            page.latest_entry().map(|entry| entry.id.clone()),
            Some(group.id.clone())
        );

        // The rendered row carries count and first/last time; its detail
        // expands to the exact individual records.
        use crate::evidence_view::{EvidenceRow, EvidenceSpec};
        use ratatui::{Terminal, backend::TestBackend};
        let spec = EvidenceSpec {
            title: "Activity",
            inspector: "Selected operation",
            columns: &[("Time", 4), ("Action", 5), ("Result", 2)],
            empty: "No recorded actions on this page · diagnostics in Findings (7).",
        };
        let mut table = spec.table(vec![EvidenceRow {
            cells: vec![
                group.time_label(),
                group.action_label(),
                group.result.label().into(),
            ],
            details: fields
                .iter()
                .map(|field| agenturm_kernel::MetricRow {
                    label: field.label.into(),
                    value: field.value.clone(),
                })
                .collect(),
        }]);
        table.work_log = vec![group.clone()];
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| table.draw_with_inspector(frame, frame.area(), 0, true))
                .unwrap();
            let text = terminal.backend().to_string();
            assert!(text.contains("3× pytest"), "{width}×{height}: {text}");
            assert!(
                text.contains("00:00:01–00:00:03"),
                "{width}×{height}: {text}"
            );
            assert!(
                text.contains("Record") && text.contains("pytest"),
                "{width}×{height}: {text}"
            );
            assert!(!text.contains("Check · test"), "{width}×{height}: {text}");
            assert!(!text.contains("event-check-1"), "{width}×{height}: {text}");
        }
    }

    #[test]
    fn grouped_selection_expands_and_back_restores_filter_worker_scope_and_row() {
        use agenturm_kernel::{ExtensionId, PaneModel, Snapshot};
        use std::collections::BTreeMap;
        let id = ExtensionId::parse("app.session-activity").unwrap();
        let snapshot = Snapshot {
            panes: BTreeMap::from([(
                id.clone(),
                PaneModel {
                    title: "Activity".into(),
                    rows: Vec::new(),
                },
            )]),
            ..Snapshot::default()
        };
        let group = group_records(vec![
            check_entry(1_000_000_000, "event-check-1", "call-1"),
            check_entry(2_000_000_000, "event-check-2", "call-2"),
            check_entry(3_000_000_000, "event-check-3", "call-3"),
        ]);
        let mut failed = entry(WorkLogAction::Command, WorkLogResult::Failed);
        failed.label = "Shell command".into();
        failed.observed_at_unix_ns = 4_000_000_000;
        failed.id.invocation.observed_at_unix_ns = 4_000_000_000;
        failed.id.invocation.event_id = "event-fail".into();
        failed.id.operation_id = Some("call-fail".into());
        failed.actor = WorkActor::Worker {
            display_name: "worker-b".into(),
        };
        failed.id.worker_id = Some("worker-b".into());
        let mut user = entry(WorkLogAction::UserRequest, WorkLogResult::Recorded);
        user.label = "User request".into();
        user.observed_at_unix_ns = 5_000_000_000;
        user.id.invocation.observed_at_unix_ns = 5_000_000_000;
        user.id.invocation.event_id = "event-user".into();
        user.id.operation_id = None;
        let table = detail_table(vec![group.clone(), failed.clone(), user.clone()]);
        let mut model = crate::UiModel::from_snapshot(snapshot);
        model.evidence.insert(id, table);
        model.set_viewport(120, 32);
        let selected_id = |model: &crate::UiModel| {
            model
                .selected_evidence()
                .and_then(|table| {
                    table
                        .work_log
                        .get(model.evidence_actual_row()?)
                        .map(|entry| entry.id.clone())
                })
                .expect("selected entry")
        };
        assert_eq!(selected_id(&model), group.id);

        // f cycles filters while the grouped row keeps its identity.
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Changes));
        assert_eq!(model.evidence_visible(), Some(&[][..]));
        assert_eq!(model.cycle_work_log_filter(), Some(WorkLogFilter::Commands));
        assert_eq!(model.evidence_visible(), Some(&[0, 1][..]));
        assert_eq!(selected_id(&model), group.id);

        // # references expose every exact grouped invocation without
        // changing filter, selected row or worker scope.
        assert!(model.evidence_key(crossterm::event::KeyCode::Char('#')));
        assert!(model.selected_evidence().unwrap().show_references);
        let references = model.selected_evidence_references();
        for event in ["event-check-1", "event-check-2", "event-check-3"] {
            assert!(
                references.iter().any(|row| row.value.contains(event)),
                "missing grouped ref {event}: {references:?}"
            );
        }
        assert!(model.evidence_key(crossterm::event::KeyCode::Char('#')));
        assert!(!model.selected_evidence().unwrap().show_references);

        // Enter expands the selected group; Esc returns to the same filter,
        // selected identity and row position.
        model.scroll = 0;
        assert!(model.evidence_key(crossterm::event::KeyCode::Enter));
        assert!(model.evidence_inspection.is_some());
        assert!(model.evidence_key(crossterm::event::KeyCode::Esc));
        assert!(model.evidence_inspection.is_none());
        assert_eq!(model.evidence_visible(), Some(&[0, 1][..]));
        assert_eq!(model.scroll, 0);
        assert_eq!(selected_id(&model), group.id);

        // Esc on the list clears the filter and restores the same group row.
        assert!(model.evidence_key(crossterm::event::KeyCode::Esc));
        assert_eq!(model.evidence_visible(), None);
        assert_eq!(model.scroll, 0);
        assert_eq!(selected_id(&model), group.id);

        // W includes the grouped worker scope exactly once and filters rows.
        let status = model.cycle_work_log_worker().expect("worker status");
        assert!(status.contains("main agent only"), "{status}");
        assert_eq!(model.evidence_visible(), Some(&[0, 2][..]));
        let status = model.cycle_work_log_worker().expect("worker status");
        assert!(status.contains("one worker"), "{status}");
        assert_eq!(model.evidence_visible(), Some(&[1][..]));
        let status = model.cycle_work_log_worker().expect("worker status");
        assert!(status.contains("all workers"), "{status}");
        assert_eq!(model.evidence_visible(), None);
    }

    #[test]
    fn failure_evidence_helpers_cover_operation_failures_only() {
        for action in [
            WorkLogAction::Command,
            WorkLogAction::Check,
            WorkLogAction::FileEdit,
            WorkLogAction::FileOperation,
            WorkLogAction::Mcp,
        ] {
            let row = entry(action, WorkLogResult::Failed);
            assert!(row.failure_evidence_available(), "{action:?}");
            assert_eq!(row.failure_evidence_hint(), Some("N failure evidence"));
            assert!(!entry(action, WorkLogResult::Succeeded).failure_evidence_available());
        }
        for action in [WorkLogAction::UserRequest, WorkLogAction::Permission] {
            let row = entry(action, WorkLogResult::Failed);
            assert!(!row.failure_evidence_available(), "{action:?}");
            assert!(row.failure_evidence_hint().is_none());
        }
    }
}
