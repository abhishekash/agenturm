//! Generic terminal rendering for kernel snapshots.
//!
//! The UI consumes data-only panes and never switches on extension IDs. It
//! owns terminal lifecycle and keyboard state, while the app supplies an
//! immutable snapshot prepared outside the render loop.

#![forbid(unsafe_code)]

mod components;
mod decision_commands;
pub mod decision_health;
pub mod decision_privacy;
pub mod decision_refresh;
pub mod decision_visits;
mod display_title;
pub mod evidence_inbox;
mod evidence_view;
mod findings;
pub mod first_visit;
mod help;
mod keymap;
pub mod lifecycle;
mod live_receiver;
mod loaded_view;
pub mod metric_history;
mod operation_table;
pub mod outcome;
mod overview_action;
mod palette;
mod pane_filter;
mod permission_timeline;
pub mod reviewed;
mod theme;
pub mod time_format;
pub mod tracing_setup;
pub mod usage_chart;
#[cfg(test)]
mod visual_fixture;
pub mod work_log;
mod workbench;
mod workspace;
pub use display_title::human_task_title;
pub use evidence_view::{EvidenceRow, EvidenceSpec, EvidenceTable, EvidenceTables};
pub use findings::{
    FINDING_PERMISSION_REQUIRED, FindingAvailability, FindingEvaluation, FindingGroup,
    FindingOccurrence, FindingSource, FindingsPage,
};
pub use operation_table::{ConfiguredMcpServer, McpInventory, OperationRow, OperationTables};
pub use operation_table::{OperationIdentity, TraceOperationTarget};

pub use live_receiver::{
    LiveFindingKind, LiveFindingMember, LiveFindingMemberKind, LiveFindingPage, LiveFindingRow,
    LiveFindingSeverity, LiveFindingTarget, LiveOwner, LivePage, LiveRequest, LiveResponse,
    LiveReviewMode, LiveReviewSelection, LiveReviewTarget, LiveRow, run_live_receiver,
    run_live_receiver_with_evidence, run_live_receiver_with_review,
};
pub use loaded_view::LoadedView;

pub use workbench::evaluation::{
    EvaluationDetailEntry, EvaluationPage, EvaluationRead, EvaluationRow, EvaluationView,
    TraceEvaluationEntry,
};
pub use workbench::investigation::{
    FailureIncidentView, FailureRecoveryState, InvestigationKind, InvestigationMatch,
    InvestigationPage, InvestigationRead, LocalHistoryFile, SelectedHistory,
};
pub use workbench::storage_settings::{
    STORAGE_PROFILES, StorageAccess, StorageAgeLimit, StorageBudgetPressure, StorageByteLimit,
    StorageCleanupCategory, StorageCleanupCoverage, StorageCleanupPolicyCategory,
    StorageCleanupPreview, StorageCleanupProtection, StorageCleanupQuery, StorageFileView,
    StorageFiles, StorageHumanBytes, StorageLimitOrigin, StorageLimits, StorageLogicalEstimate,
    StorageMaintenance, StoragePolicy, StoragePolicyStamp, StoragePressure, StorageProfileKind,
    StorageProfileState, StorageProtected, StorageProtectedComponent, StorageProtectionDimension,
    StorageProtectionState, StorageReplayOverhead, StorageSavedPreferences,
    StorageSavedPreferencesState, StorageSettingsQuery, StorageSettingsView, StorageStatusKind,
    StorageUsage,
};
pub use workbench::workflow_resume::{ResumeRuntime, WorkflowResume};

pub use agenturm_kernel::workflow_notifications::WorkflowDelivery;
pub use permission_timeline::{
    PermissionEvent, PermissionEventKind, PermissionEventRef, PermissionRoute, PermissionTimeline,
};
pub use workbench::{
    ConversationAccess, ConversationPage, ConversationPart, ConversationPartKind,
    ConversationPartState, CurrentHostSample, HandoffEntry, OperationDetailEntry,
    OperationDetailKind, PinnedReviewQuery, PromptAvailability, PromptDelivery, PromptEntry,
    PromptHistoryCursor, PromptHistoryPage, ReplyEntry, ReplyFinality, RequestActions,
    RequestEntry, RequestLiveStatus, RequestProof, ReviewDocumentRequest, ReviewEditSelection,
    ReviewExcerpt, ReviewFormat, ReviewNoteEntry, TaskDecisionEntry, TaskEntry, TelemetryLogEntry,
    TelemetrySpanEntry, WorkAnchor, WorkCommand, WorkResult, WorkflowAlertInbox,
};

pub use overview_action::{
    OverviewAction, OverviewActionLocality, OverviewActionTarget, OverviewActionTargetKind,
    work_log_target_match_rank,
};
pub use work_log::{
    WorkActor, WorkAgent, WorkEditCounts, WorkLogAction, WorkLogCoverage, WorkLogEntry,
    WorkLogEntryId, WorkLogFilter, WorkLogGroup, WorkLogPage, WorkLogResult,
};

/// Shared human provider/runtime label: configured display names first, then
/// explicit OTLP source labeling, then the existing presentation aliases.
pub fn provider_label_for_source(source: &str, configured: Option<&str>) -> String {
    workspace::command_center::provider_label_for_source(source, configured)
}
pub use workspace::changes;
pub use workspace::command_center::{HomeRow, HomeSections, RequestCoverage};
pub use workspace::{
    DecisionHomePage, HistorySelection, HomeEvidence, HomeReview, McpSearchScope,
    NativeSessionContext, ProjectOrigin, RecordedSession, RequestContinuation, ReviewVersion,
    RosterWakeSignal, SessionCatalog, SessionCursor, SessionView, WorkerOutcome, WorkspaceControls,
    WorkspaceExit, WorkspaceRequest, WorkspaceResponse, WorkspaceSource, WorkspaceView,
    decision_home_enabled, run_workspace, run_workspace_with_progressive_tracing,
    run_workspace_with_readers, run_workspace_with_roster_signal, run_workspace_with_stop,
    run_workspace_with_tracing,
};

use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::{ExtensionId, MetricRow, ObservationPosition, Snapshot};
use components::pane as panel;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use std::collections::BTreeMap;
use std::io;
use theme::wrap_cells as wrap_display_width;
use theme::wrap_words as wrap_display_words;

const VERSION_BADGE: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const MIN_WIDTH: u16 = 38;
const MIN_HEIGHT: u16 = 8;

#[derive(Clone, Debug, Eq, PartialEq)]
struct Pane {
    id: Option<ExtensionId>,
    title: String,
    rows: Vec<MetricRow>,
}

/// Width-specific wrapping for the active generic pane. Styles are resolved
/// when drawing so changing themes does not invalidate the text layout.
#[derive(Clone, Debug, Eq, PartialEq)]
struct WrappedPane {
    pane: usize,
    width: u16,
    lines: Vec<WrappedLine>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct WrappedLine {
    text: String,
    label_end: Option<usize>,
    /// Logical source row within the pane (including the Overview prefix),
    /// used to preserve the reading position across resize reflow.
    source: usize,
}

/// Keyboard and selection state for a rendered kernel snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UiModel {
    panes: Vec<Pane>,
    evidence: EvidenceTables,
    /// Page-local filter per selected evidence pane. The committed query moves
    /// with the pane across older/newer pages; the draft only lives here.
    evidence_filter: BTreeMap<ExtensionId, pane_filter::Filter>,
    /// Row indices for committed filters only; unfiltered tables use identity
    /// indexing. Draft edits, scrolling and resize do not rebuild these.
    evidence_projection: BTreeMap<ExtensionId, Vec<usize>>,
    /// Python's Activity Prompts control, projected from typed NativeRequest
    /// rows and retained while moving among evidence panes.
    activity_requests_only: bool,
    /// Work-log kind filter (`f` cycles All/Files/Commands/Checks/MCP/Errors)
    /// per work-log pane. Applies to the loaded page only.
    work_log_filter: BTreeMap<ExtensionId, WorkLogFilter>,
    /// Work-log worker scope per pane: absent means all admitted workers,
    /// `Some(None)` means main-agent records only, `Some(Some(id))` one
    /// exact worker. Derived from loaded evidence (see coverage note).
    work_log_worker: BTreeMap<ExtensionId, Option<String>>,
    work_log_anchor: BTreeMap<ExtensionId, WorkLogEntryId>,
    /// Last reading position per evidence pane, so switching inspector tabs
    /// and returning restores the prior selection/scroll instead of the latest row.
    pane_scroll: BTreeMap<ExtensionId, usize>,
    evidence_inspection: Option<evidence_view::Inspection>,
    selected: usize,
    scroll: usize,
    scroll_limit: usize,
    scroll_page: usize,
    viewport_width: u16,
    viewport_height: u16,
    wrapped_pane: Option<WrappedPane>,
    /// Preferred reading anchor across viewport changes: (source row, wrapped
    /// offset within that row). Cleared by ordinary scrolling or page changes.
    scroll_anchor: Option<(usize, usize)>,
    /// Preferred detail-reading offset across viewport changes.
    inspection_resize_anchor: Option<usize>,
    /// Transient, exact-identity conversation rows for the overview pane.
    /// Cleared whenever a new page replaces this model or identity changes.
    overview_prefix: Vec<MetricRow>,
    overview_reply_available: bool,
    observations: usize,
    truncated: bool,
    older_cursor: Option<ObservationPosition>,
    help: bool,
    turn_available: bool,
    in_turn: bool,
}

impl UiModel {
    pub fn from_snapshot(snapshot: Snapshot) -> Self {
        let older_cursor = if snapshot.observations_truncated {
            snapshot
                .observations
                .first()
                .map(|row| ObservationPosition {
                    observed_at_unix_ns: row.observed_at_unix_ns,
                    harness_id: row.harness_id.as_str().to_owned(),
                    event_id: row.event_id.clone(),
                    revision: row.revision,
                    snapshot_id: snapshot.history_snapshot_id,
                })
        } else {
            None
        };
        let mut panes: Vec<_> = snapshot
            .panes
            .into_iter()
            .map(|(id, pane)| Pane {
                id: Some(id),
                title: visible_text(&pane.title),
                rows: pane.rows,
            })
            .collect();
        if !snapshot.metrics.is_empty() {
            panes.push(Pane {
                id: None,
                title: "Metrics".into(),
                rows: snapshot
                    .metrics
                    .into_iter()
                    .flat_map(|(extension_id, rows)| {
                        rows.into_iter().map(move |row| MetricRow {
                            label: format!("{} · {}", extension_id.as_str(), row.label),
                            value: row.value,
                        })
                    })
                    .collect(),
            });
        }
        if !snapshot.failures.is_empty() {
            panes.push(Pane {
                id: None,
                title: "Attention".into(),
                rows: snapshot
                    .failures
                    .into_iter()
                    .map(|failure| MetricRow {
                        label: format!("{} · {:?}", failure.extension_id.as_str(), failure.stage),
                        value: failure.message,
                    })
                    .collect(),
            });
        }
        Self {
            panes,
            evidence: EvidenceTables::new(),
            evidence_filter: BTreeMap::new(),
            evidence_projection: BTreeMap::new(),
            activity_requests_only: false,
            work_log_filter: BTreeMap::new(),
            work_log_worker: BTreeMap::new(),
            work_log_anchor: BTreeMap::new(),
            pane_scroll: BTreeMap::new(),
            evidence_inspection: None,
            selected: 0,
            scroll: 0,
            scroll_limit: 0,
            scroll_page: 0,
            viewport_width: 0,
            viewport_height: 0,
            wrapped_pane: None,
            scroll_anchor: None,
            inspection_resize_anchor: None,
            overview_prefix: Vec::new(),
            overview_reply_available: false,
            observations: snapshot.observations.len(),
            truncated: snapshot.observations_truncated,
            older_cursor,
            help: false,
            turn_available: false,
            in_turn: false,
        }
    }

    /// Replace the transient conversation prefix above the observed-work
    /// rows of the Session overview pane. The observed rows are preserved.
    /// Review keeps its own reading position across periodic conversation
    /// refreshes; the renderer clamps against its own layout.
    pub(crate) fn set_overview_conversation(
        &mut self,
        rows: Vec<MetricRow>,
        reply_available: bool,
    ) {
        let changed =
            self.overview_prefix != rows || self.overview_reply_available != reply_available;
        self.overview_prefix = rows;
        self.overview_reply_available = reply_available;
        if changed {
            self.wrapped_pane = None;
        }
    }

    pub(crate) fn clear_overview_conversation(&mut self) {
        if self.overview_prefix.is_empty() && !self.overview_reply_available {
            return;
        }
        self.overview_prefix.clear();
        self.overview_reply_available = false;
        self.wrapped_pane = None;
        self.scroll_anchor = None;
        self.scroll = self.scroll.min(self.scroll_limit);
    }

    pub(crate) fn overview_reply_available(&self) -> bool {
        self.overview_reply_available
    }

    pub fn older_cursor(&self) -> Option<&ObservationPosition> {
        self.older_cursor.as_ref()
    }

    pub fn selected_title(&self) -> Option<&str> {
        self.panes
            .get(self.selected)
            .map(|pane| pane.title.as_str())
    }

    /// Restores a pane by its stable identity and keeps the reading position
    /// when the same pane still exists. A missing identity falls back to the
    /// nearest deterministic row and reports that the prior pane is gone.
    pub(crate) fn restore_view(&mut self, title: Option<&str>, scroll: usize) -> bool {
        self.evidence_inspection = None;
        self.inspection_resize_anchor = None;
        self.scroll_anchor = None;
        let Some(title) = title else {
            self.scroll = 0;
            self.update_scroll_limit();
            return false;
        };
        if let Some(index) = self.panes.iter().position(|pane| pane.title == title) {
            self.selected = index;
            self.scroll = scroll;
            self.update_scroll_limit();
            true
        } else {
            self.selected = self.selected.min(self.panes.len().saturating_sub(1));
            self.scroll = 0;
            self.update_scroll_limit();
            false
        }
    }

    pub fn select_next(&mut self) {
        if !self.panes.is_empty() {
            self.select_pane((self.selected + 1) % self.panes.len());
        }
    }

    pub fn select_previous(&mut self) {
        if !self.panes.is_empty() {
            self.select_pane(self.selected.checked_sub(1).unwrap_or(self.panes.len() - 1));
        }
    }

    fn select_pane(&mut self, index: usize) {
        if let Some(previous) = self.selected_evidence_id()
            && self.evidence.contains_key(&previous)
        {
            self.pane_scroll.insert(previous, self.scroll);
        }
        let target = self.panes.get(index).and_then(|pane| pane.id.clone());
        self.selected = index;
        self.evidence_inspection = None;
        self.inspection_resize_anchor = None;
        self.scroll_anchor = None;
        self.scroll = target
            .and_then(|id| self.pane_scroll.get(&id).copied())
            .unwrap_or(0);
        self.update_scroll_limit();
    }

    pub(crate) fn pane_position_saved(&self, id: &ExtensionId) -> bool {
        self.pane_scroll.contains_key(id)
    }

    fn select_latest_action(&mut self) {
        if self
            .selected_evidence()
            .is_some_and(EvidenceTable::is_work_log)
        {
            self.update_scroll_limit();
            self.scroll_anchor = None;
            self.scroll = self.scroll_limit;
        }
    }

    /// Selected Work log row when it is a failed operation with retained
    /// failure evidence available through the shared failure investigation.
    pub(crate) fn selected_work_log_failure(&self) -> Option<&WorkLogEntry> {
        let table = self.selected_evidence()?;
        if !table.is_work_log() {
            return None;
        }
        let actual = self.evidence_actual_row()?;
        let entry = table.work_log.get(actual)?;
        entry.failure_evidence_available().then_some(entry)
    }

    pub fn set_viewport(&mut self, width: u16, height: u16) {
        let resized = (width, height) != (self.viewport_width, self.viewport_height);
        let evidence_selected = self.selected_evidence().is_some();
        if resized
            && !evidence_selected
            && self.viewport_width > 0
            && self.viewport_height > 0
            && self.scroll_anchor.is_none()
        {
            self.scroll_anchor = self.capture_scroll_anchor();
        }
        self.viewport_width = width;
        self.viewport_height = height;
        self.update_scroll_limit();
        if resized {
            if evidence_selected {
                self.scroll_anchor = None;
            } else if let Some(anchor) = self.scroll_anchor
                && let Some(line) = self.wrapped_line_for_anchor(anchor)
            {
                self.scroll = line.min(self.scroll_limit);
            }
            if self.evidence_inspection.is_some() {
                let (_, limit) = self.evidence_inspection_bounds();
                if let Some(inspection) = &mut self.evidence_inspection {
                    let preferred = self.inspection_resize_anchor.unwrap_or(inspection.offset);
                    self.inspection_resize_anchor = Some(preferred);
                    inspection.offset = preferred.min(limit);
                }
            }
        }
    }

    fn capture_scroll_anchor(&self) -> Option<(usize, usize)> {
        let wrapped = self.wrapped_pane.as_ref()?;
        if wrapped.pane != self.selected {
            return None;
        }
        let line = wrapped.lines.get(self.scroll)?;
        let start = wrapped
            .lines
            .iter()
            .position(|candidate| candidate.source == line.source)?;
        Some((line.source, self.scroll.saturating_sub(start)))
    }

    fn wrapped_line_for_anchor(&self, anchor: (usize, usize)) -> Option<usize> {
        let wrapped = self.wrapped_pane.as_ref()?;
        if wrapped.pane != self.selected {
            return None;
        }
        let start = wrapped
            .lines
            .iter()
            .position(|line| line.source == anchor.0)
            .or_else(|| wrapped.lines.iter().position(|line| line.source > anchor.0))
            .unwrap_or_else(|| wrapped.lines.len().saturating_sub(1));
        let source = wrapped.lines.get(start)?.source;
        let count = wrapped
            .lines
            .iter()
            .filter(|line| line.source == source)
            .count();
        let within = if source == anchor.0 {
            anchor.1.min(count.saturating_sub(1))
        } else {
            0
        };
        Some(start.saturating_add(within))
    }

    /// Update terminal dimensions without recomputing the generic pane limit.
    /// The Review renderer sets its own wrapped-line limit during draw, so a
    /// resize preserves the reader's scroll instead of clamping it to the old
    /// pane projection.
    pub(crate) fn set_viewport_preserving_scroll(&mut self, width: u16, height: u16) {
        let resized = (width, height) != (self.viewport_width, self.viewport_height);
        self.viewport_width = width;
        self.viewport_height = height;
        if resized {
            self.wrapped_pane = None;
        }
    }

    fn selected_evidence(&self) -> Option<&EvidenceTable> {
        let id = self.panes.get(self.selected)?.id.as_ref()?;
        self.evidence.get(id)
    }

    fn selected_evidence_id(&self) -> Option<ExtensionId> {
        self.panes.get(self.selected)?.id.clone()
    }

    fn refresh_evidence_projection(&mut self, id: &ExtensionId) {
        let requests_only = self.activity_requests_only
            && self.panes.iter().any(|pane| {
                pane.id.as_ref() == Some(id)
                    && matches!(pane.title.as_str(), "Activity" | "Work log")
            });
        let matcher = self
            .evidence_filter
            .get(id)
            .and_then(pane_filter::Filter::matcher);
        let kind_filter = self
            .work_log_filter
            .get(id)
            .copied()
            .unwrap_or(WorkLogFilter::All);
        let worker_scope = self.work_log_worker.get(id);
        let work_log_active = kind_filter != WorkLogFilter::All || worker_scope.is_some();
        let Some(table) = self.evidence.get_mut(id) else {
            return;
        };
        table.work_log_filter = kind_filter;
        if !requests_only && matcher.is_none() && !work_log_active {
            self.evidence_projection.remove(id);
            return;
        }
        let rows = table
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                if requests_only && !table.native_request_rows.contains(&index) {
                    return None;
                }
                if work_log_active && let Some(entry) = table.work_log.get(index) {
                    if !kind_filter.matches(entry) {
                        return None;
                    }
                    if let Some(worker) = worker_scope
                        && &entry.id.worker_id != worker
                    {
                        return None;
                    }
                }
                matcher
                    .as_ref()
                    .is_none_or(|matcher| {
                        let references = if table.show_references {
                            table.reference_rows(index)
                        } else {
                            Vec::new()
                        };
                        matcher.matches(
                            row.cells
                                .iter()
                                .map(String::as_str)
                                .chain(
                                    row.details
                                        .iter()
                                        .flat_map(|row| [row.label.as_str(), row.value.as_str()]),
                                )
                                .chain(
                                    table
                                        .context
                                        .iter()
                                        .flat_map(|row| [row.label.as_str(), row.value.as_str()]),
                                )
                                .chain(
                                    references
                                        .iter()
                                        .flat_map(|row| [row.label.as_str(), row.value.as_str()]),
                                ),
                        )
                    })
                    .then_some(index)
            })
            .collect();
        self.evidence_projection.insert(id.clone(), rows);
    }

    /// Actual row indices, in render order, or `None` for identity indexing.
    fn evidence_visible(&self) -> Option<&[usize]> {
        let id = self.panes.get(self.selected)?.id.as_ref()?;
        self.evidence_projection.get(id).map(Vec::as_slice)
    }

    pub(crate) fn activity_requests_only(&self) -> bool {
        self.activity_requests_only
            && matches!(self.selected_title(), Some("Activity" | "Work log"))
    }

    pub(crate) fn activity_requests_available(&self) -> bool {
        matches!(self.selected_title(), Some("Activity" | "Work log"))
            && self.selected_evidence().is_some()
            && self.evidence_inspection.is_none()
            && !self.evidence_filter_editing()
    }

    /// Only a typed native request marks an Activity row, never its visible label or chat text.
    pub(crate) fn toggle_activity_requests(&mut self) -> Option<bool> {
        if !self.activity_requests_available() {
            return None;
        }
        let id = self.selected_evidence_id()?;
        let previous = self.evidence_actual_row();
        self.activity_requests_only = !self.activity_requests_only;
        self.refresh_evidence_projection(&id);
        self.scroll = previous
            .and_then(|actual| match self.evidence_visible() {
                Some(visible) => visible.binary_search(&actual).ok(),
                None => Some(actual),
            })
            .unwrap_or(0);
        self.update_scroll_limit();
        Some(self.activity_requests_only)
    }

    /// Work-log controls are available only on a work-log table, outside
    /// the inspector and outside text entry (filter draft owns letters).
    pub(crate) fn work_log_available(&self) -> bool {
        self.evidence_inspection.is_none()
            && !self.evidence_filter_editing()
            && self
                .selected_evidence()
                .is_some_and(EvidenceTable::is_work_log)
    }

    /// Footer/status label for the active work-log scope, e.g.
    /// `Work log · Commands · loaded actions · W worker: all loaded`.
    pub(crate) fn work_log_scope_label(&self) -> Option<String> {
        if !self.work_log_available() {
            return None;
        }
        let id = self.selected_evidence_id()?;
        let kind = self.work_log_filter.get(&id).copied().unwrap_or_default();
        let worker = match self.work_log_worker.get(&id) {
            None => "all workers on this page".to_owned(),
            Some(None) => "main agent only".to_owned(),
            Some(Some(_)) => "one worker".to_owned(),
        };
        let refs = self
            .selected_evidence()
            .is_some_and(|table| table.show_references);
        Some(format!(
            "Work log · {} · loaded actions · worker: {worker} · # references {}",
            kind.label(),
            if refs { "shown" } else { "hidden" }
        ))
    }

    fn reselect_after_projection_change(
        &mut self,
        id: &ExtensionId,
        previous_actual: Option<usize>,
    ) {
        self.scroll = previous_actual
            .and_then(|actual| match self.evidence_visible() {
                Some(visible) => visible.binary_search(&actual).ok(),
                None => Some(actual),
            })
            .unwrap_or(0);
        let _ = id;
        self.update_scroll_limit();
    }

    fn store_work_log_anchor(&mut self) {
        let Some(id) = self.selected_evidence_id() else {
            return;
        };
        let Some(actual) = self.evidence_actual_row() else {
            return;
        };
        let Some(entry_id) = self
            .evidence
            .get(&id)
            .and_then(|table| table.work_log.get(actual))
            .map(|entry| entry.id.clone())
        else {
            return;
        };
        self.work_log_anchor.insert(id, entry_id);
    }

    fn restore_work_log_anchor(&mut self, id: &ExtensionId) {
        let anchor = self.work_log_anchor.get(id).cloned();
        let visible_len = self.evidence_visible().map_or_else(
            || self.evidence.get(id).map_or(0, |table| table.rows.len()),
            <[usize]>::len,
        );
        let position = anchor.and_then(|anchor| {
            let actual = self
                .evidence
                .get(id)?
                .work_log
                .iter()
                .position(|entry| entry.id == anchor)?;
            self.evidence_visible()?
                .iter()
                .position(|index| *index == actual)
        });
        self.scroll = position.unwrap_or_else(|| self.scroll.min(visible_len.saturating_sub(1)));
        self.update_scroll_limit();
    }

    /// Select the exact local Work log row behind an Overview action target.
    /// Exact technical references are shown for the selected row; private
    /// payload detail is never revealed by this navigation.
    pub(crate) fn focus_work_log_target(&mut self, target: &OverviewActionTarget) -> bool {
        let Some(pane_index) = self.panes.iter().position(|pane| {
            pane.id.as_ref().is_some_and(|id| {
                self.evidence
                    .get(id)
                    .is_some_and(EvidenceTable::is_work_log)
            })
        }) else {
            return false;
        };
        let Some(id) = self.panes[pane_index].id.clone() else {
            return false;
        };
        let Some(table) = self.evidence.get_mut(&id) else {
            return false;
        };
        let mut ranked: Vec<(u8, usize)> = table
            .work_log
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                work_log_target_match_rank(entry, target).map(|rank| (rank, index))
            })
            .collect();
        let Some(best_rank) = ranked.iter().map(|(rank, _)| *rank).min() else {
            return false;
        };
        ranked.retain(|(rank, _)| *rank == best_rank);
        let matching: Vec<usize> = ranked.into_iter().map(|(_, index)| index).collect();
        let selected_index = if matching.len() == 1 {
            matching[0]
        } else if let Some(occurrence) = target.occurrence {
            let position = usize::try_from(occurrence)
                .ok()
                .and_then(|n| n.checked_sub(1))
                .unwrap_or(usize::MAX);
            let Some(index) = matching.get(position).copied() else {
                return false;
            };
            index
        } else {
            matching[0]
        };
        let anchor = table.work_log[selected_index].id.clone();
        table.show_references = true;
        if table.references.len() < table.rows.len() {
            table.references.resize(table.rows.len(), Vec::new());
        }
        let existing = table.reference_rows(selected_index);
        let mut extra = Vec::new();
        if let Some(turn) = &target.turn_id
            && !existing.iter().any(|row| row.label == "Turn")
        {
            extra.push(agenturm_kernel::MetricRow {
                label: "Turn".into(),
                value: turn.clone(),
            });
        }
        if let Some(occurrence) = target.occurrence
            && !existing.iter().any(|row| row.label == "Occurrence")
        {
            extra.push(agenturm_kernel::MetricRow {
                label: "Occurrence".into(),
                value: occurrence.to_string(),
            });
        }
        if !existing
            .iter()
            .any(|row| row.value.contains(target.event_id.as_str()))
            && !extra
                .iter()
                .any(|row| row.value.contains(target.event_id.as_str()))
        {
            extra.push(agenturm_kernel::MetricRow {
                label: "Event".into(),
                value: format!("{} · revision {}", target.event_id, target.revision),
            });
        }
        if !extra.is_empty() {
            table.references[selected_index].extend(extra);
        }
        self.selected = pane_index;
        self.work_log_filter.remove(&id);
        self.work_log_worker.remove(&id);
        self.evidence_filter.remove(&id);
        self.activity_requests_only = false;
        self.evidence_inspection = None;
        self.inspection_resize_anchor = None;
        self.work_log_anchor.insert(id.clone(), anchor);
        self.refresh_evidence_projection(&id);
        self.scroll = match self.evidence_visible() {
            Some(visible) => visible.binary_search(&selected_index).unwrap_or(0),
            None => selected_index,
        };
        self.update_scroll_limit();
        true
    }

    fn clear_work_log_filter(&mut self) -> Option<WorkLogFilter> {
        if !self.work_log_available() {
            return None;
        }
        let id = self.selected_evidence_id()?;
        let current = self.work_log_filter.get(&id).copied().unwrap_or_default();
        if current == WorkLogFilter::All {
            return None;
        }
        self.work_log_filter.insert(id.clone(), WorkLogFilter::All);
        self.refresh_evidence_projection(&id);
        self.restore_work_log_anchor(&id);
        Some(WorkLogFilter::All)
    }

    /// `f`: cycle All -> Changes -> Commands -> Failures -> Requests while
    /// keeping the cursor on the selected entry identity.
    pub(crate) fn cycle_work_log_filter(&mut self) -> Option<WorkLogFilter> {
        if !self.work_log_available() {
            return None;
        }
        let id = self.selected_evidence_id()?;
        let current = self.work_log_filter.get(&id).copied().unwrap_or_default();
        if current == WorkLogFilter::All || !self.work_log_anchor.contains_key(&id) {
            self.store_work_log_anchor();
        }
        let next = current.next();
        self.work_log_filter.insert(id.clone(), next);
        self.refresh_evidence_projection(&id);
        self.restore_work_log_anchor(&id);
        Some(next)
    }

    /// `#`: toggle technical source/event/revision references.
    pub(crate) fn toggle_work_log_references(&mut self) -> Option<bool> {
        if !self.work_log_available() {
            return None;
        }
        let id = self.selected_evidence_id()?;
        let previous = self.evidence_actual_row();
        let shown = {
            let table = self.evidence.get_mut(&id)?;
            table.show_references = !table.show_references;
            table.show_references
        };
        self.refresh_evidence_projection(&id);
        self.reselect_after_projection_change(&id, previous);
        Some(shown)
    }

    /// `#`: toggle exact references for any selected evidence row that has
    /// them, including trace spans. The `/` draft owns printable keys.
    pub(crate) fn toggle_references(&mut self) -> Option<bool> {
        if self.evidence_filter_editing() {
            return None;
        }
        let id = self.selected_evidence_id()?;
        let actual = self.evidence_actual_row()?;
        let previous = actual;
        let shown = {
            let table = self.evidence.get_mut(&id)?;
            if !table.has_references(actual) {
                return None;
            }
            table.show_references = !table.show_references;
            table.show_references
        };
        self.refresh_evidence_projection(&id);
        self.reselect_after_projection_change(&id, Some(previous));
        Some(shown)
    }

    /// Worker options derived from the loaded entries, in first-seen
    /// order: main agent (`None`) first, then each admitted worker.
    fn work_log_worker_options(&self, id: &ExtensionId) -> Vec<Option<String>> {
        let mut options: Vec<Option<String>> = Vec::new();
        if let Some(table) = self.evidence.get(id) {
            for entry in &table.work_log {
                if !options.contains(&entry.id.worker_id) {
                    options.push(entry.id.worker_id.clone());
                }
            }
        }
        options
    }

    /// `W`: cycle all workers → main only → each loaded worker.
    /// Returns a status line that discloses page-derived coverage.
    pub(crate) fn cycle_work_log_worker(&mut self) -> Option<String> {
        if !self.work_log_available() {
            return None;
        }
        let id = self.selected_evidence_id()?;
        let options = self.work_log_worker_options(&id);
        if options.len() <= 1 {
            return Some(
                "Work log worker · only the main agent appears on this page · workers derived from loaded evidence"
                    .into(),
            );
        }
        let previous = self.evidence_actual_row();
        let current = self.work_log_worker.get(&id).cloned();
        // Cycle: All(None absent) -> options[0] -> options[1] -> ... -> All
        let mut order: Vec<Option<Option<String>>> = vec![None];
        order.extend(options.iter().cloned().map(Some));
        let next = match order.iter().position(|scope| *scope == current) {
            Some(index) => order[(index + 1) % order.len()].clone(),
            None => order[0].clone(),
        };
        match next {
            None => {
                self.work_log_worker.remove(&id);
            }
            Some(worker) => {
                self.work_log_worker.insert(id.clone(), worker);
            }
        }
        self.refresh_evidence_projection(&id);
        self.reselect_after_projection_change(&id, previous);
        let partial = self.truncated;
        let label = match self.work_log_worker.get(&id) {
            None => "all workers on this page".to_owned(),
            Some(None) => "main agent only".to_owned(),
            Some(Some(_)) => "one worker".to_owned(),
        };
        Some(format!(
            "Work log worker · {label} · derived from loaded evidence{}",
            if partial {
                " · partial page, earlier workers may be missing"
            } else {
                ""
            }
        ))
    }

    fn evidence_actual_row(&self) -> Option<usize> {
        match self.evidence_visible() {
            Some(visible) => visible.get(self.scroll).copied(),
            None => self
                .selected_evidence()?
                .rows
                .get(self.scroll)
                .map(|_| self.scroll),
        }
    }

    pub(crate) fn evidence_filter_editing(&self) -> bool {
        self.selected_evidence_id()
            .and_then(|id| self.evidence_filter.get(&id))
            .is_some_and(pane_filter::Filter::editing)
    }

    #[cfg(test)]
    pub(crate) fn evidence_filter_label(&self) -> Option<String> {
        let search = self
            .selected_evidence_id()
            .and_then(|id| self.evidence_filter.get(&id))
            .and_then(pane_filter::Filter::label);
        match (self.activity_requests_only(), search) {
            (true, Some(search)) => Some(format!("Agent requests only · {search}")),
            (true, None) => Some("Agent requests only · F all activity".into()),
            (false, search) => search,
        }
    }

    /// Applies `/`, editing keys and Esc-clear to the selected evidence pane.
    pub(crate) fn evidence_filter_key(&mut self, key: KeyCode) -> bool {
        if self.evidence_inspection.is_some() {
            return false;
        }
        let Some(id) = self.selected_evidence_id() else {
            return false;
        };
        if !self.evidence.contains_key(&id) {
            return false;
        }
        let previous_actual = self.evidence_actual_row();
        let filter = self.evidence_filter.entry(id.clone()).or_default();
        match filter.key(key) {
            pane_filter::FilterKey::Ignored => false,
            pane_filter::FilterKey::Handled => true,
            pane_filter::FilterKey::Changed => {
                self.refresh_evidence_projection(&id);
                self.scroll = match self.evidence_visible() {
                    Some(visible) => pane_filter::selection(visible, previous_actual).unwrap_or(0),
                    None => previous_actual.unwrap_or(0),
                };
                self.update_scroll_limit();
                self.evidence_inspection = None;
                self.inspection_resize_anchor = None;
                true
            }
        }
    }

    /// Adopts the committed filters of the previous page for panes that still
    /// exist. A draft is deliberately not carried: only an applied query is
    /// part of the retained page identity.
    fn inherit_evidence_filters(&mut self, previous: &Self) {
        self.scroll_anchor = None;
        self.activity_requests_only = previous.activity_requests_only;
        for (id, filter) in &previous.evidence_filter {
            if self.evidence.contains_key(id) {
                self.evidence_filter.insert(id.clone(), filter.committed());
            }
        }
        for (id, filter) in &previous.work_log_filter {
            if self.evidence.contains_key(id) {
                self.work_log_filter.insert(id.clone(), *filter);
            }
        }
        for (id, worker) in &previous.work_log_worker {
            if self.evidence.contains_key(id) {
                self.work_log_worker.insert(id.clone(), worker.clone());
            }
        }
        for id in self.evidence.keys().cloned().collect::<Vec<_>>() {
            self.refresh_evidence_projection(&id);
        }
        // Preserve the selected operation by stable entry identity across
        // a refresh, never by raw index: a new latest page must not move
        // the reader to a different operation.
        let previous_id = previous.selected_evidence_id();
        let previous_actual = previous.evidence_actual_row();
        let previous_row = previous
            .selected_evidence()
            .zip(previous_actual)
            .and_then(|(table, actual)| table.rows.get(actual))
            .cloned();
        let mut restored = false;
        if let (Some(previous_id), Some(previous_entry)) = (
            previous_id.as_ref(),
            previous
                .selected_evidence()
                .filter(|table| table.is_work_log())
                .and_then(|table| table.work_log.get(previous.evidence_actual_row()?)),
        ) && let Some(table) = self.evidence.get(previous_id)
            && table.is_work_log()
            && let Some(position) = table
                .work_log
                .iter()
                .position(|entry| entry.id == previous_entry.id)
        {
            self.selected = self
                .panes
                .iter()
                .position(|pane| pane.id.as_ref() == Some(previous_id))
                .unwrap_or(self.selected);
            self.scroll = match self.evidence_visible() {
                Some(visible) => visible.binary_search(&position).unwrap_or(0),
                None => position,
            };
            restored = true;
        }
        if !restored
            && let (Some(previous_id), Some(previous_row)) = (previous_id.as_ref(), previous_row)
            && let Some(table) = self.evidence.get(previous_id)
            && let Some(position) = table.rows.iter().position(|row| {
                row.cells == previous_row.cells && row.details == previous_row.details
            })
        {
            self.selected = self
                .panes
                .iter()
                .position(|pane| pane.id.as_ref() == Some(previous_id))
                .unwrap_or(self.selected);
            self.scroll = match self.evidence_visible() {
                Some(visible) => visible.binary_search(&position).unwrap_or(0),
                None => position,
            };
        }
        self.update_scroll_limit();
    }

    /// Export target for the selected evidence row: pane title, row, visible
    /// position and total visible rows.
    pub(crate) fn selected_evidence_export(&self) -> Option<(&str, &EvidenceRow, usize, usize)> {
        let table = self.selected_evidence()?;
        let pane = self.panes.get(self.selected)?;
        let actual = self.evidence_actual_row()?;
        Some((
            pane.title.as_str(),
            table.rows.get(actual)?,
            self.scroll,
            self.evidence_visible()
                .map_or(table.rows.len(), <[usize]>::len),
        ))
    }

    /// Exact references visible for the selected evidence row when `#` is on.
    pub(crate) fn selected_evidence_references(&self) -> Vec<MetricRow> {
        let Some(table) = self.selected_evidence() else {
            return Vec::new();
        };
        if !table.show_references {
            return Vec::new();
        }
        let Some(actual) = self.evidence_actual_row() else {
            return Vec::new();
        };
        table.reference_rows(actual)
    }

    pub(crate) fn selected_evidence_has_references(&self) -> bool {
        let Some(table) = self.selected_evidence() else {
            return false;
        };
        let Some(actual) = self.evidence_actual_row() else {
            return false;
        };
        table.has_references(actual)
    }

    pub(crate) fn selected_trace_operation_targets(&self) -> Option<&[TraceOperationTarget]> {
        let table = self.selected_evidence()?;
        if !table.is_traces() {
            return None;
        }
        let actual = self.evidence_actual_row()?;
        table.operation_targets.get(actual).map(Vec::as_slice)
    }

    pub(crate) fn select_pane_title(&mut self, title: &str) -> bool {
        let Some(index) = self.panes.iter().position(|pane| pane.title == title) else {
            return false;
        };
        self.selected = index;
        self.scroll = 0;
        self.evidence_inspection = None;
        self.inspection_resize_anchor = None;
        self.update_scroll_limit();
        true
    }

    /// Routes input to the active metadata inspector before regular history keys.
    fn evidence_key(&mut self, key: KeyCode) -> bool {
        if self.help {
            return false;
        }
        if self.evidence_inspection.is_none() {
            if key == KeyCode::Esc && self.evidence_filter_key(key) {
                return true;
            }
            if key == KeyCode::Esc && self.clear_work_log_filter().is_some() {
                return true;
            }
            // Work-log controls never fire while the `/` draft owns text.
            if !self.evidence_filter_editing() {
                match key {
                    KeyCode::Char('f') if self.cycle_work_log_filter().is_some() => return true,
                    KeyCode::Char('#') if self.toggle_references().is_some() => {
                        return true;
                    }
                    KeyCode::Char('W') if self.cycle_work_log_worker().is_some() => return true,
                    _ => {}
                }
            }
            if key == KeyCode::Enter
                && let Some(actual) = self.evidence_actual_row()
            {
                self.evidence_inspection = self
                    .selected_evidence()
                    .and_then(|table| table.open_inspection(actual));
            }
            return self.evidence_inspection.is_some();
        }
        self.inspection_resize_anchor = None;
        match key {
            KeyCode::Esc => self.evidence_inspection = None,
            KeyCode::Char('q' | '?') | KeyCode::F(1) => return false,
            KeyCode::Char('#') if self.toggle_references().is_some() => {}
            _ => {
                let (page, limit) = self.evidence_inspection_bounds();
                if let Some(inspection) = &mut self.evidence_inspection {
                    inspection.key(key, page, limit);
                }
            }
        }
        true
    }

    fn evidence_inspection_bounds(&self) -> (usize, usize) {
        let page = usize::from(self.viewport_height.saturating_sub(6).max(1));
        let limit = self
            .selected_evidence()
            .zip(self.evidence_actual_row())
            .map_or(0, |(table, row)| {
                table.inspection_limit(row, self.viewport_width, page)
            });
        (page, limit)
    }

    fn update_scroll_limit(&mut self) {
        if let Some(table) = self.selected_evidence() {
            let visible = self
                .evidence_visible()
                .map_or(table.rows.len(), <[usize]>::len);
            self.wrapped_pane = None;
            self.scroll_limit = visible.saturating_sub(1);
            self.scroll_page = usize::from(self.viewport_height.saturating_sub(8).max(1));
            self.scroll = self.scroll.min(self.scroll_limit);
            return;
        }
        let Some(pane) = self.panes.get(self.selected) else {
            self.wrapped_pane = None;
            self.scroll = 0;
            self.scroll_limit = 0;
            self.scroll_page = 0;
            return;
        };
        let width = self.viewport_width.saturating_sub(2).max(1);
        let wrapped = &mut self.wrapped_pane;
        if wrapped
            .as_ref()
            .is_none_or(|cache| (cache.pane, cache.width) != (self.selected, width))
        {
            *wrapped = Some(WrappedPane {
                pane: self.selected,
                width,
                lines: pane_lines(pane, width, &self.overview_prefix),
            });
        }
        let visible_lines = usize::from(self.viewport_height.saturating_sub(8).max(1));
        self.scroll_page = visible_lines;
        self.scroll_limit = wrapped
            .as_ref()
            .unwrap()
            .lines
            .len()
            .saturating_sub(visible_lines)
            .min(usize::from(u16::MAX));
        self.scroll = self.scroll.min(self.scroll_limit);
    }

    fn scroll_down(&mut self) {
        self.scroll_anchor = None;
        self.scroll = self.scroll.saturating_add(1).min(self.scroll_limit);
    }

    fn scroll_up(&mut self) {
        self.scroll_anchor = None;
        self.scroll = self.scroll.saturating_sub(1);
    }

    fn select_metrics(&mut self) {
        self.selected = self
            .panes
            .iter()
            .position(|pane| pane.id.is_none() && pane.title == "Metrics")
            .unwrap_or_else(|| {
                self.panes.push(Pane {
                    id: None,
                    title: "Metrics".into(),
                    rows: Vec::new(),
                });
                self.panes.len() - 1
            });
        self.scroll_anchor = None;
        self.scroll = 0;
        self.update_scroll_limit();
    }

    /// Applies one key press. Returns true when the user requests exit.
    pub fn handle_key(&mut self, key: KeyCode) -> bool {
        if keymap::is_help(key) || (self.help && key == KeyCode::Esc) {
            self.help = !self.help;
            return false;
        }
        if self.help {
            return key == KeyCode::Char('q');
        }
        let selected_work_log = self
            .selected_evidence()
            .is_some_and(EvidenceTable::is_work_log);
        let quit = match key {
            KeyCode::Char('q') | KeyCode::Esc => true,
            KeyCode::Right | KeyCode::Tab => {
                self.select_next();
                false
            }
            KeyCode::Left | KeyCode::BackTab => {
                self.select_previous();
                false
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll_down();
                false
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll_up();
                false
            }
            KeyCode::PageDown => {
                let page = self.scroll_page.max(1);
                self.scroll = self.scroll.saturating_add(page).min(self.scroll_limit);
                false
            }
            KeyCode::PageUp => {
                let page = self.scroll_page.max(1);
                self.scroll = self.scroll.saturating_sub(page);
                false
            }
            KeyCode::Home => {
                self.scroll_anchor = None;
                self.scroll = 0;
                false
            }
            KeyCode::End => {
                self.scroll_anchor = None;
                self.scroll = self.scroll_limit;
                false
            }
            _ => false,
        };
        if !quit
            && selected_work_log
            && matches!(
                key,
                KeyCode::Down
                    | KeyCode::Up
                    | KeyCode::Char('j' | 'k')
                    | KeyCode::Home
                    | KeyCode::End
            )
        {
            self.store_work_log_anchor();
        }
        quit
    }
}

/// Runs the terminal UI and restores the terminal on every return path.
pub fn run(mut snapshot: Snapshot) -> io::Result<()> {
    snapshot.observations_truncated = false;
    run_with_history(snapshot, |_| Ok(None))
}

/// Host-provided identity and lifecycle for a selectable recorded turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedTurn {
    pub harness_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub worker_id: Option<String>,
    pub snapshot_id: ReadSnapshot,
    /// Latest recorded observation time in this turn, used to lead ordinary
    /// turn labels with human-readable time instead of opaque keys.
    pub observed_at_unix_ns: u64,
    pub lifecycle: Option<(String, Option<String>)>,
}

#[derive(Debug)]
pub struct TurnReviewTargets {
    pub selected: Option<usize>,
    /// Aligned to the exact turn's evidence table, not the visible filter.
    pub events: Vec<(String, u32)>,
}

#[derive(Default)]
pub struct HistoryFeatures {
    /// Full provenance for the Details tab, disclosed with `#`.
    pub session_references: Option<Vec<MetricRow>>,
    /// One contextual Overview action bound to the selected lead's exact target.
    pub overview_action: Option<OverviewAction>,
    /// Exact inspector panes built from the same unprojected session page.
    pub inspector_panes: Box<[(SessionView, ExtensionId)]>,
    /// Ordered continuation of the unfiltered history page.
    pub continuation: Option<Box<ObservationPosition>>,
    pub metric_history: Option<Box<agenturm_kernel::retained_history::MetricHistoryPage>>,
    pub usage_history: Option<Box<usage_chart::UsageChartData>>,
    pub findings: Option<(ExtensionId, FindingsPage)>,
    pub mcp_inventory: Option<McpInventory>,
    pub review_edit_preview: bool,
    pub permission_timeline: Option<Box<PermissionTimeline>>,
    pub turn_review_targets: Option<Box<TurnReviewTargets>>,
}

pub struct HistoryPage {
    pub features: HistoryFeatures,
    pub snapshot: Snapshot,
    pub history_identity: Option<String>,
    pub turns: Vec<RecordedTurn>,
    pub initial_pane: Option<ExtensionId>,
    pub review_pane: Option<ExtensionId>,
    pub operation_details: Vec<OperationDetailEntry>,
    pub private_telemetry_history: Option<String>,
    pub operation_tables: OperationTables,
    pub evidence_tables: EvidenceTables,
}

struct PageView {
    session_references: Option<Vec<MetricRow>>,
    showing_session_references: bool,
    overview_action: Option<OverviewAction>,
    inspector_panes: Box<[(SessionView, ExtensionId)]>,
    snapshot_id: ReadSnapshot,
    review_before: Option<ObservationPosition>,
    review_events: Vec<ObservationPosition>,
    history_identity: Option<String>,
    ui: UiModel,
    turns: Vec<RecordedTurn>,
    turn_picker: Option<ListState>,
    review_pane: Option<ExtensionId>,
    operation_details: Vec<OperationDetailEntry>,
    operation_table: operation_table::Browser,
    findings: Option<(ExtensionId, findings::Browser)>,
    operation_picker: Option<(OperationDetailKind, ListState)>,
    review_edit_preview: bool,
    turn_review_targets: Option<Box<TurnReviewTargets>>,
    /// Tab-focus position across the Review control strip. The list is fixed
    /// so focus order is deterministic at every width.
    review_control: Option<usize>,
    telemetry_spans: Vec<TelemetrySpanEntry>,
    evaluation_traces: Vec<TraceEvaluationEntry>,
    evaluation_picker: Option<ListState>,
    /// Exact origin for a trace-to-operation jump on this immutable page.
    trace_return: Option<(String, usize)>,
    trace_picker: Option<TraceOperationPicker>,
}

struct TraceOperationPicker {
    targets: Vec<TraceOperationTarget>,
    selection: ListState,
    origin: (String, usize),
}

impl PageView {
    fn new(page: HistoryPage, in_turn: bool) -> Self {
        let selected = page
            .initial_pane
            .as_ref()
            .and_then(|pane| page.snapshot.panes.keys().position(|id| id == pane));
        let telemetry_spans = if let Some(history_identity) = &page.private_telemetry_history {
            page.snapshot
                .observations
                .iter()
                .rev()
                .filter_map(|observation| {
                    TelemetrySpanEntry::from_observation(
                        observation,
                        page.snapshot.history_snapshot_id,
                        history_identity,
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let evaluation_traces = workbench::evaluation::trace_entries(&page.snapshot);
        let snapshot_id = page.snapshot.history_snapshot_id;
        let review_events = page
            .snapshot
            .observations
            .iter()
            .map(|row| ObservationPosition {
                observed_at_unix_ns: row.observed_at_unix_ns,
                harness_id: row.harness_id.as_str().into(),
                event_id: row.event_id.clone(),
                revision: row.revision,
                snapshot_id,
            })
            .collect();
        let mut ui = UiModel::from_snapshot(page.snapshot);
        if ui.truncated
            && let Some(continuation) = page.features.continuation
            && continuation.snapshot_id == snapshot_id
        {
            ui.older_cursor = Some(*continuation);
        }
        ui.evidence = page.evidence_tables;
        if let Some(selected) = selected {
            ui.selected = selected;
        }
        ui.in_turn = in_turn;
        ui.turn_available = !in_turn && !page.turns.is_empty();
        if let Some(index) = page
            .features
            .turn_review_targets
            .as_ref()
            .and_then(|targets| targets.selected)
        {
            ui.scroll = index;
            ui.update_scroll_limit();
        }
        Self {
            snapshot_id,
            session_references: page.features.session_references,
            showing_session_references: false,
            overview_action: page.features.overview_action,
            inspector_panes: page.features.inspector_panes,
            review_before: None,
            review_events,
            history_identity: page.history_identity,
            ui,
            turns: page.turns,
            turn_picker: None,
            review_pane: page.review_pane,
            operation_details: page.operation_details,
            operation_table: operation_table::Browser::new(
                page.operation_tables,
                page.features.mcp_inventory,
            ),
            findings: page
                .features
                .findings
                .map(|(id, data)| (id, findings::Browser::new(data))),
            operation_picker: None,
            review_edit_preview: page.features.review_edit_preview,
            turn_review_targets: page.features.turn_review_targets,
            review_control: None,
            telemetry_spans,
            evaluation_traces,
            evaluation_picker: None,
            trace_return: None,
            trace_picker: None,
        }
    }

    fn jump_to_trace_operation(
        &mut self,
        target: &TraceOperationTarget,
        origin: (String, usize),
    ) -> Result<(), &'static str> {
        if !self.ui.select_pane_title("Operations") {
            return Err("Operations pane is unavailable on this page");
        }
        match self.operation_table.select_trace_target(&self.ui, target) {
            Ok(()) => {
                self.trace_return = Some(origin);
                Ok(())
            }
            Err(message) => {
                self.ui.restore_view(Some(&origin.0), origin.1);
                Err(message)
            }
        }
    }
    fn inherit_filters(&mut self, previous: &Self) {
        self.operation_table
            .inherit_filters(&previous.operation_table);
        self.ui.inherit_evidence_filters(&previous.ui);
        if let (Some((id, next)), Some((previous_id, prior))) =
            (&mut self.findings, &previous.findings)
            && id == previous_id
        {
            next.set_filter(prior.filter());
        }
    }

    fn active_findings(&mut self) -> Option<&mut findings::Browser> {
        let selected = self.ui.panes.get(self.ui.selected)?.id.as_ref()?;
        self.findings
            .as_mut()
            .filter(|(id, _)| id == selected)
            .map(|(_, browser)| browser)
    }

    fn reviewing(&self) -> bool {
        self.review_pane.as_ref().is_some_and(|review| {
            self.ui
                .panes
                .get(self.ui.selected)
                .and_then(|pane| pane.id.as_ref())
                == Some(review)
        })
    }
}

/// Runs the inspector with bounded older-page navigation.
pub fn run_with_history(
    snapshot: Snapshot,
    mut load_older: impl FnMut(&ObservationPosition) -> io::Result<Option<Snapshot>>,
) -> io::Result<()> {
    let initial = HistoryPage {
        features: Default::default(),
        history_identity: None,
        snapshot,
        turns: Vec::new(),
        initial_pane: None,
        review_pane: None,
        operation_details: Vec::new(),
        private_telemetry_history: None,
        operation_tables: Default::default(),
        evidence_tables: Default::default(),
    };
    run_with_turn_activity(initial, |_, before| {
        let Some(cursor) = before else {
            return Ok(None);
        };
        Ok(load_older(cursor)?.map(|snapshot| HistoryPage {
            features: Default::default(),
            history_identity: None,
            snapshot,
            turns: Vec::new(),
            initial_pane: None,
            review_pane: None,
            operation_details: Vec::new(),
            private_telemetry_history: None,
            operation_tables: Default::default(),
            evidence_tables: Default::default(),
        }))
    })
}

/// Navigates immutable, data-only pages supplied by the application.
pub fn run_with_turn_activity(
    initial: HistoryPage,
    mut load_page: impl FnMut(
        Option<&RecordedTurn>,
        Option<&ObservationPosition>,
    ) -> io::Result<Option<HistoryPage>>,
) -> io::Result<()> {
    let mut appearance = theme::Picker::new();
    let mut page = PageView::new(initial, false);
    let mut newer_pages = Vec::<PageView>::new();
    let mut overview = None;
    let mut active_turn = None;
    const MAX_CACHED_NEWER_PAGES: usize = 4;
    ratatui::run(|terminal| {
        loop {
            let area = terminal.size()?;
            page.ui.set_viewport(area.width, area.height);
            terminal.draw(|frame| {
                draw(
                    frame,
                    &page.ui,
                    !newer_pages.is_empty(),
                    page.turn_picker
                        .as_mut()
                        .map(|state| (page.turns.as_slice(), state)),
                );
                appearance.draw(frame);
            })?;
            if let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                if appearance.key(key) {
                    continue;
                }
                if keymap::interrupt(key) {
                    break Ok(());
                }
                let code = keymap::plain(key).unwrap_or_else(|| {
                    if keymap::back(key) {
                        KeyCode::Esc
                    } else {
                        KeyCode::Null
                    }
                });
                if let Some(selection) = &mut page.turn_picker {
                    match code {
                        KeyCode::Char('q') => break Ok(()),
                        KeyCode::Esc => page.turn_picker = None,
                        KeyCode::Down | KeyCode::Char('j') => {
                            let current = selection.selected().unwrap_or_default();
                            selection.select(Some((current + 1).min(page.turns.len() - 1)));
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            let current = selection.selected().unwrap_or_default();
                            selection.select(Some(current.saturating_sub(1)));
                        }
                        KeyCode::Enter => {
                            if let Some(turn) = selection
                                .selected()
                                .and_then(|index| page.turns.get(index))
                                .cloned()
                                && let Some(detail) = load_page(Some(&turn), None)?
                            {
                                overview = Some((
                                    std::mem::replace(&mut page, PageView::new(detail, true)),
                                    std::mem::take(&mut newer_pages),
                                ));
                                active_turn = Some(turn);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                if page.ui.evidence_key(code) {
                    continue;
                }
                match code {
                    keymap::OLDER if !page.ui.help => {
                        if let Some(cursor) = page.ui.older_cursor()
                            && let Some(next) = load_page(active_turn.as_ref(), Some(cursor))?
                        {
                            let previous = std::mem::replace(
                                &mut page,
                                PageView::new(next, active_turn.is_some()),
                            );
                            if newer_pages.len() == MAX_CACHED_NEWER_PAGES {
                                newer_pages.remove(0);
                            }
                            newer_pages.push(previous);
                        }
                    }
                    keymap::NEWER if !page.ui.help => {
                        if let Some(newer) = newer_pages.pop() {
                            page = newer;
                        }
                    }
                    keymap::LATEST if !page.ui.help => {
                        if let Some(latest) = load_page(active_turn.as_ref(), None)? {
                            let mut next = PageView::new(latest, active_turn.is_some());
                            if let Some(title) = page.ui.selected_title() {
                                next.ui.restore_view(Some(title), page.ui.scroll);
                            }
                            page = next;
                            newer_pages.clear();
                        }
                    }
                    KeyCode::Char('t' | 'T') if page.ui.turn_available && !page.ui.help => {
                        page.turn_picker = Some(ListState::default().with_selected(Some(0)));
                    }
                    KeyCode::Esc if active_turn.is_some() && !page.ui.help => {
                        if let Some((previous, cached)) = overview.take() {
                            page = previous;
                            newer_pages = cached;
                        }
                        active_turn = None;
                    }
                    key if page.ui.handle_key(key) => break Ok(()),
                    _ => {}
                }
            }
        }
    })
}

const HELP_CLOSE_HINT: &str = "Esc, F1 or ? close help · q quit";

fn draw(
    frame: &mut Frame,
    model: &UiModel,
    has_newer_page: bool,
    turn_picker: Option<(&[RecordedTurn], &mut ListState)>,
) {
    draw_at(
        frame,
        frame.area(),
        model,
        has_newer_page,
        turn_picker,
        None,
        None,
    );
}

fn draw_at(
    frame: &mut Frame,
    area: Rect,
    model: &UiModel,
    has_newer_page: bool,
    turn_picker: Option<(&[RecordedTurn], &mut ListState)>,
    labels: Option<&workspace::command_center::CatalogLabels>,
    pointer: Option<&mut workspace::navigation::Pointer>,
) {
    frame.render_widget(
        Block::default().style(surface(theme::palette().canvas)),
        area,
    );
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        frame.render_widget(
            Paragraph::new("Terminal too small · widen the window to inspect Agenturm")
                .centered()
                .style(theme::foreground(theme::palette().primary)),
            area,
        );
        return;
    }

    if !model.help
        && turn_picker.is_none()
        && let Some(table) = model.selected_evidence()
    {
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(area);
        frame.render_widget(
            Block::default().style(surface(theme::palette().canvas)),
            area,
        );
        evidence_view::header(frame, model, head, pointer);
        let rows = model.evidence_visible();
        let refs = if model.selected_evidence_has_references() && !table.is_work_log() {
            " · # refs"
        } else {
            ""
        };
        let failure_hint = if model.selected_work_log_failure().is_some() {
            " · N failure evidence"
        } else {
            ""
        };
        let keys = if let Some(inspection) = &model.evidence_inspection {
            table.draw_expanded_filtered(frame, body, rows, model.scroll, inspection);
            format!("↑↓ scroll · PgUp/PgDn page{refs}{failure_hint} · Esc back")
        } else if table.is_work_log() {
            table.draw_with_inspector_filtered(frame, body, rows, model.scroll, true);
            format!(
                "↑↓ select · Enter detail · / filter · f kind · C command · # refs · W worker{failure_hint} · ? help"
            )
        } else if table.spec.title == "Activity" {
            table.draw_with_inspector_filtered(frame, body, rows, model.scroll, true);
            format!(
                "↑↓ select · Enter inspect · / filter{refs} · F requests only · ←/→ panes · ? help"
            )
        } else if model
            .selected_trace_operation_targets()
            .is_some_and(|targets| targets.len() == 1)
        {
            table.draw_with_inspector_filtered(frame, body, rows, model.scroll, true);
            format!(
                "↑↓ select · Enter inspect · o linked operation · / filter{refs} · ←/→ panes · ? help"
            )
        } else if model
            .selected_trace_operation_targets()
            .is_some_and(|targets| targets.len() > 1)
        {
            table.draw_with_inspector_filtered(frame, body, rows, model.scroll, true);
            format!(
                "↑↓ select · Enter inspect · o choose linked span · / filter{refs} · ←/→ panes · ? help"
            )
        } else {
            table.draw_with_inspector_filtered(frame, body, rows, model.scroll, true);
            format!("↑↓ select · Enter inspect · / filter{refs} · ←/→ panes · ? help")
        };
        let [state, controls] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(foot);
        let active_filter = model
            .selected_evidence_id()
            .and_then(|id| model.evidence_filter.get(&id));
        let label = if model.activity_requests_only() {
            "Agent requests only · Filter page:"
        } else {
            "Filter page:"
        };
        if let Some(field) = active_filter.and_then(|f| f.field(label, state.width)) {
            frame.render_widget(Paragraph::new(field), state);
        } else if model.activity_requests_only() {
            frame.render_widget(
                Paragraph::new("Agent requests only · F all activity").style(theme::muted()),
                state,
            );
        } else if let Some(scope) = model.work_log_scope_label() {
            frame.render_widget(Paragraph::new(scope).style(theme::muted()), state);
        }
        let keys = active_filter
            .and_then(pane_filter::Filter::keys)
            .unwrap_or(keys.as_str());
        frame.render_widget(Paragraph::new(components::legend(keys, controls)), controls);
        return;
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .split(area);
    let mut header: Vec<Span<'_>> = Vec::new();
    if model.truncated {
        header.push(Span::styled(
            " Older history available",
            theme::foreground(theme::palette().primary),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(header)).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(theme::foreground(theme::palette().border_subtle)),
        ),
        rows[0],
    );

    let picking_turn = turn_picker.is_some();
    if let Some((turns, state)) = turn_picker {
        render_turn_picker(frame, turns, state, labels, rows[1], "Turns on this page");
    } else if model.panes.is_empty() {
        frame.render_widget(
            Paragraph::new("No panes are registered yet.\nAdd a UI contribution to inspect data.")
                .block(panel("Overview"))
                .wrap(Wrap { trim: true }),
            rows[1],
        );
    } else {
        render_panes(frame, model, rows[1], pointer);
    }

    let footer = if picking_turn {
        "↑/↓ select · Enter open · Esc back".to_owned()
    } else {
        history_keys(model, has_newer_page)
    };
    frame.render_widget(
        Paragraph::new(components::legend(&footer, rows[2])).centered(),
        rows[2],
    );
}

fn history_keys(model: &UiModel, has_newer_page: bool) -> String {
    if model.help {
        return HELP_CLOSE_HINT.to_owned();
    }
    let mut ids = vec![keymap::id::THEMES, keymap::id::HELP, keymap::id::QUIT];
    if model.older_cursor.is_some() {
        ids.insert(0, keymap::id::OLDER_PAGE);
    }
    if has_newer_page {
        ids.insert(0, keymap::id::NEWER_PAGE);
    }
    format!(" ←/→ or Tab panes · ↑↓ scroll · {} ", keymap::hint(&ids))
}

fn render_turn_picker(
    frame: &mut Frame,
    turns: &[RecordedTurn],
    state: &mut ListState,
    labels: Option<&workspace::command_center::CatalogLabels>,
    area: Rect,
    title: &'static str,
) {
    let items = turns.iter().map(|turn| {
        let (status, reason) = turn
            .lifecycle
            .as_ref()
            .map_or(("No lifecycle recorded", None), |(status, reason)| {
                (status.as_str(), reason.as_deref())
            });
        let reason = reason.map_or_else(String::new, |reason| format!(" · {reason}"));
        let time = crate::time_format::timestamp(turn.observed_at_unix_ns);
        let summary = visible_text(&format!("{time} · {status}{reason}"));
        let owner = labels.map_or_else(
            || {
                let provider = crate::provider_label_for_source(&turn.harness_id, None);
                format!(
                    "{} {}",
                    provider,
                    if turn.worker_id.is_some() {
                        "worker"
                    } else {
                        "session"
                    }
                )
            },
            |labels| {
                labels.owner_context(&WorkAnchor {
                    source: turn.harness_id.clone(),
                    session: turn.session_id.clone(),
                    worker: turn.worker_id.clone(),
                    turn: Some(turn.turn_id.clone()),
                })
            },
        );
        // Exact worker-turn selection needs the precise turn reference
        // alongside the readable time; ordinary session turn lists keep the
        // readable label and leave exact metadata to the turn view.
        let owner = if title == " Worker turns " {
            format!("{owner} · turn {}", visible_text(&turn.turn_id))
        } else if turn.worker_id.is_some() && !owner.to_lowercase().contains("worker") {
            format!("{owner} · worker")
        } else {
            owner
        };
        if area.height < 6 {
            return ListItem::new(visible_text(&format!("{summary} · {owner}")));
        }
        ListItem::new(Text::from(vec![
            Line::from(summary),
            Line::from(visible_text(&owner)),
        ]))
    });
    let list = List::new(items)
        .block(panel(title))
        .highlight_style(selection_style())
        .highlight_symbol("› ");
    frame.render_stateful_widget(list, area, state);
}

fn render_panes(
    frame: &mut Frame,
    model: &UiModel,
    area: Rect,
    pointer: Option<&mut workspace::navigation::Pointer>,
) {
    let [bar, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    draw_view_bar(frame, model, bar, pointer);
    render_selected_pane(frame, model, body);
}

fn draw_view_bar(
    frame: &mut Frame,
    model: &UiModel,
    area: Rect,
    pointer: Option<&mut workspace::navigation::Pointer>,
) {
    // Scroll the strip just enough to keep the active pane visible on a split terminal.
    let mut tabs = Vec::new();
    let mut used = 0;
    let mut first = 0;
    for (index, pane) in model.panes.iter().enumerate() {
        let tab = components::tab(format!(" {} ", pane.title), index == model.selected);
        if index > model.selected && used + tab.width() > usize::from(area.width) {
            break;
        }
        used += tab.width();
        tabs.push(tab);
        while index <= model.selected && used > usize::from(area.width) && tabs.len() > 1 {
            used -= tabs.remove(0).width();
            first += 1;
        }
    }
    if let Some(pointer) = pointer {
        let mut x = area.x;
        for (index, span) in tabs.iter().enumerate() {
            pointer.pane(area, x, span, first + index);
            x += span.width() as u16;
        }
    }
    frame.render_widget(Paragraph::new(Line::from(tabs)), area);
}

pub(crate) fn render_selected_pane(frame: &mut Frame, model: &UiModel, area: Rect) {
    render_selected_pane_in(frame, model, area, true);
}

/// Render the selected pane body without repeating a section title already
/// shown by the inspector tab strip.
pub(crate) fn render_selected_pane_untitled(frame: &mut Frame, model: &UiModel, area: Rect) {
    render_selected_pane_in(frame, model, area, false);
}

fn render_selected_pane_in(frame: &mut Frame, model: &UiModel, area: Rect, show_title: bool) {
    let Some(pane) = model.panes.get(model.selected) else {
        frame.render_widget(
            Paragraph::new("No section content is available for this session.")
                .wrap(Wrap { trim: true })
                .block(panel("Session inspector")),
            area,
        );
        return;
    };
    let block = if show_title {
        panel(pane.title.as_str())
    } else {
        ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::TOP)
            .padding(ratatui::widgets::Padding::new(1, 1, 0, 1))
            .border_style(theme::foreground(theme::palette().border_subtle))
            .style(surface(theme::palette().surface))
    };
    let inner = block.inner(area);
    let width = inner.width.max(1);
    let uncached;
    let lines = if let Some(cache) = &model.wrapped_pane
        && (cache.pane, cache.width) == (model.selected, width)
    {
        &cache.lines
    } else {
        uncached = pane_lines(pane, width, &model.overview_prefix);
        &uncached
    };
    let lines = lines
        .iter()
        .skip(usize::from(model.scroll as u16))
        .take(usize::from(inner.height))
        .map(|line| {
            if pane.rows.is_empty() {
                Line::styled(line.text.as_str(), theme::muted())
            } else if let Some(end) = line.label_end {
                let (label, value) = line.text.split_at(end);
                Line::from(vec![Span::styled(label, label_style()), Span::raw(value)])
            } else {
                Line::from(line.text.as_str())
            }
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn overview_lead_row(label: &str) -> bool {
    matches!(
        label,
        "Waiting"
            | "Failed operation"
            | "Current work"
            | "Stale checks"
            | "Outcome"
            | "Needs action"
            | "Failure"
            | "Active"
    )
}

fn pane_lines(pane: &Pane, width: u16, prefix: &[MetricRow]) -> Vec<WrappedLine> {
    let width = usize::from(width);
    let mut output = Vec::new();
    let mut source = 0usize;
    let mut push_row = |row: &MetricRow| {
        let label = visible_text(&row.label);
        let text = format!("{label}  {}", visible_text(&row.value));
        for (index, text) in wrap_display_words(&text, width).into_iter().enumerate() {
            let label_end = (index == 0 && text.starts_with(&label)).then_some(label.len());
            output.push(WrappedLine {
                text,
                label_end,
                source,
            });
        }
        source += 1;
    };
    if pane.title == "Session overview" && !prefix.is_empty() {
        let mut rows = pane.rows.as_slice();
        if rows
            .first()
            .is_some_and(|row| overview_lead_row(&row.label))
        {
            push_row(&rows[0]);
            rows = &rows[1..];
        }
        for row in prefix {
            push_row(row);
        }
        for row in rows {
            push_row(row);
        }
    } else {
        for row in &pane.rows {
            push_row(row);
        }
    }
    if output.is_empty() {
        return vec![WrappedLine {
            text: "No data in this view yet".into(),
            label_end: None,
            source: 0,
        }];
    }
    output
}

fn colors() -> bool {
    static ENABLED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("NO_COLOR").is_none());
    *ENABLED
}

fn surface(background: Color) -> Style {
    if colors() {
        Style::default().fg(theme::palette().text).bg(background)
    } else {
        Style::default()
    }
}

fn heading_style() -> Style {
    theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD)
}

fn label_style() -> Style {
    theme::muted()
}

fn selection_style() -> Style {
    if colors() {
        surface(theme::palette().cursor)
            .fg(theme::palette().on_cursor)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
    }
}

fn visible_text(text: &str) -> String {
    if !text.chars().any(char::is_control) {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() {
            output.push_str(&format!("\\u{{{:x}}}", u32::from(character)));
        } else {
            output.push(character);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationScope,
        PaneModel, UiContribution,
    };
    use agenturm_lifecycle_extension_fixture::LifecyclePane;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::collections::BTreeMap;

    fn snapshot_with_panes() -> Snapshot {
        let pane = |title: &str, value: &str| PaneModel {
            title: title.into(),
            rows: vec![MetricRow {
                label: "Rows".into(),
                value: value.into(),
            }],
        };
        Snapshot {
            panes: BTreeMap::from([
                (
                    ExtensionId::parse("pane.activity").unwrap(),
                    pane("Activity", "3"),
                ),
                (
                    ExtensionId::parse("pane.usage").unwrap(),
                    pane("Usage", "2"),
                ),
            ]),
            observations: Vec::new(),
            ..Snapshot::default()
        }
    }

    #[test]
    fn older_history_cursor_is_exact_and_keeps_the_query_snapshot() {
        let mut snapshot = snapshot_with_panes();
        snapshot.observations_truncated = true;
        snapshot.history_snapshot_id = 77.into();
        snapshot.observations.push(agenturm_kernel::Observation {
            harness_id: ExtensionId::parse("harness.codex").unwrap(),
            event_id: "event-1".into(),
            revision: 2,
            identity: agenturm_kernel::ObservationIdentity {
                scope: agenturm_kernel::ObservationScope::Session,
                session_id: Some("session-1".into()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 9_007_199_254_740_993,
            kind: agenturm_kernel::ObservationKind::SessionStarted,
        });

        let model = UiModel::from_snapshot(snapshot);
        assert_eq!(
            model.older_cursor(),
            Some(&ObservationPosition {
                observed_at_unix_ns: 9_007_199_254_740_993,
                harness_id: "harness.codex".into(),
                event_id: "event-1".into(),
                revision: 2,
                snapshot_id: 77.into(),
            })
        );
    }

    #[test]
    fn pane_navigation_and_row_scrolling_are_independent() {
        let mut model = UiModel::from_snapshot(snapshot_with_panes());
        model.set_viewport(40, 10);
        assert_eq!(model.selected_title(), Some("Activity"));
        model.select_previous();
        assert_eq!(model.selected_title(), Some("Usage"));
        assert!(!model.handle_key(KeyCode::Tab));
        assert_eq!(model.selected_title(), Some("Activity"));
        assert!(!model.handle_key(KeyCode::Down));
        assert_eq!(model.scroll, 0, "one-row pane cannot scroll");
        assert!(model.handle_key(KeyCode::Char('q')));
    }

    #[test]
    fn pane_identity_restore_keeps_scroll_and_falls_back_deterministically() {
        let mut snapshot = snapshot_with_panes();
        for id in ["pane.activity", "pane.usage"] {
            snapshot
                .panes
                .get_mut(&ExtensionId::parse(id).unwrap())
                .unwrap()
                .rows = (0..40)
                .map(|index| MetricRow {
                    label: format!("Row {index}"),
                    value: index.to_string(),
                })
                .collect();
        }
        let mut model = UiModel::from_snapshot(snapshot);
        model.set_viewport(60, 18);
        assert!(model.restore_view(Some("Usage"), 7));
        assert_eq!(model.selected_title(), Some("Usage"));
        assert_eq!(model.scroll, 7);
        assert!(!model.restore_view(Some("Removed"), 3));
        assert_eq!(model.selected_title(), Some("Usage"));
        assert_eq!(model.scroll, 0);
        assert!(!model.restore_view(None, 0));
    }

    #[test]
    fn scrolling_stays_inside_the_active_pane_and_resets_on_switch() {
        let mut snapshot = snapshot_with_panes();
        snapshot
            .panes
            .get_mut(&ExtensionId::parse("pane.activity").unwrap())
            .unwrap()
            .rows = (0..4)
            .map(|index| MetricRow {
                label: format!("Row {index}"),
                value: index.to_string(),
            })
            .collect();
        let mut model = UiModel::from_snapshot(snapshot);
        model.set_viewport(40, 10);
        assert!(!model.handle_key(KeyCode::Down));
        assert_eq!(model.scroll, 1);
        assert!(!model.handle_key(KeyCode::Tab));
        assert_eq!(model.scroll, 0);
        assert_eq!(model.selected_title(), Some("Usage"));
    }

    #[test]
    fn viewport_scroll_limit_accounts_for_wrapped_text() {
        let mut snapshot = snapshot_with_panes();
        snapshot
            .panes
            .get_mut(&ExtensionId::parse("pane.activity").unwrap())
            .unwrap()
            .rows = (0..8)
            .map(|index| MetricRow {
                label: format!("Row {index}"),
                value: "A long value that must wrap in a narrow terminal to remain inspectable"
                    .into(),
            })
            .collect();
        let mut model = UiModel::from_snapshot(snapshot);
        model.set_viewport(40, 10);
        let limit = model.scroll_limit;
        assert!(limit > 8, "wrapped visual lines must be scrollable");
        for _ in 0..(limit + 4) {
            model.scroll_down();
        }
        assert_eq!(
            model.scroll, limit,
            "scroll stops at the final visible page"
        );
    }

    #[test]
    fn overview_rows_wrap_words_at_eighty_columns_and_preserve_unicode() {
        use ratatui::buffer::CellWidth;
        let pane = Pane {
            id: None,
            title: "Session overview".into(),
            rows: vec![
                MetricRow {
                    label: "Agent reported".into(),
                    value: "The refund flag stays intact after reviewing café e\u{301} 界 👩🏽‍💻 and the remaining checks completed without any further changes."
                        .into(),
                },
                MetricRow {
                    label: "You asked".into(),
                    value: "Check refund handling for duplicate payments".into(),
                },
            ],
        };
        let lines = pane_lines(&pane, 80, &[]);
        assert!(
            lines
                .iter()
                .all(|line| usize::from(line.text.as_str().cell_width()) <= 80),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.text.contains("flag")),
            "flag must stay whole at 80 columns: {lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.text.trim_end().ends_with("fl")
                || line.text.trim_start().starts_with("ag")),
            "{lines:?}"
        );
        let joined = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!joined.contains('\u{FFFD}'), "{joined}");
        assert!(
            joined.contains("café") && joined.contains('界') && joined.contains('👩'),
            "{joined}"
        );
        assert!(joined.contains("You asked") && joined.contains("duplicate payments"));
    }

    #[test]
    fn wrapped_pane_matches_full_paragraph_at_each_width() {
        let mut snapshot = snapshot_with_panes();
        snapshot
            .panes
            .get_mut(&ExtensionId::parse("pane.activity").unwrap())
            .unwrap()
            .rows = (0..50)
            .map(|i| MetricRow {
                label: format!("任务 {i:02} · Cafe\u{301}"),
                value: "修复 👩‍💻 café\t ".repeat(12),
            })
            .collect();
        let mut model = UiModel::from_snapshot(snapshot);
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        let mut reference = Terminal::new(TestBackend::new(60, 18)).unwrap();
        for (width, height) in [(60, 18), (80, 24), (120, 32), (60, 18)] {
            terminal.backend_mut().resize(width, height);
            reference.backend_mut().resize(width, height);
            model.set_viewport(width, height);
            assert_eq!(model.wrapped_pane.as_ref().unwrap().width, width - 2);
            let cached = model.wrapped_pane.as_ref().unwrap().lines.as_ptr();
            for _ in 0..5 {
                model.scroll_down();
                model.set_viewport(width, height);
                assert_eq!(model.wrapped_pane.as_ref().unwrap().lines.as_ptr(), cached);
            }
            terminal
                .draw(|frame| render_selected_pane(frame, &model, frame.area()))
                .unwrap();
            reference
                .draw(|frame| {
                    let pane = &model.panes[model.selected];
                    let lines = pane
                        .rows
                        .iter()
                        .flat_map(|row| {
                            let label = visible_text(&row.label);
                            wrap_display_words(
                                &format!("{label}  {}", visible_text(&row.value)),
                                usize::from(width - 2),
                            )
                            .into_iter()
                            .enumerate()
                            .map(move |(i, text)| {
                                if i == 0
                                    && let Some(value) = text.strip_prefix(&label)
                                {
                                    Line::from(vec![
                                        Span::styled(label.clone(), label_style()),
                                        Span::raw(value.to_owned()),
                                    ])
                                } else {
                                    Line::from(text)
                                }
                            })
                        })
                        .collect::<Vec<_>>();
                    frame.render_widget(
                        Paragraph::new(lines)
                            .block(panel(pane.title.as_str()))
                            .scroll((model.scroll as u16, 0)),
                        frame.area(),
                    );
                })
                .unwrap();
            assert_eq!(
                terminal.backend().buffer(),
                reference.backend().buffer(),
                "{width}×{height}"
            );
        }
        model.select_next();
        assert_eq!(model.wrapped_pane.as_ref().unwrap().pane, model.selected);
        assert_eq!(model.selected_title(), Some("Usage"));
        assert_eq!(model.scroll, 0);
    }

    #[test]
    fn capability_rows_are_available_in_a_generic_metrics_view() {
        let mut snapshot = snapshot_with_panes();
        snapshot.metrics.insert(
            ExtensionId::parse("capability.prompt-quality").unwrap(),
            vec![MetricRow {
                label: "Prompt efficiency".into(),
                value: "0.82".into(),
            }],
        );
        let model = UiModel::from_snapshot(snapshot);
        let metrics = model
            .panes
            .iter()
            .find(|pane| pane.title == "Metrics")
            .unwrap();
        assert_eq!(
            metrics.rows[0].label,
            "capability.prompt-quality · Prompt efficiency"
        );
        assert_eq!(metrics.rows[0].value, "0.82");
    }

    #[test]
    fn untrusted_control_characters_in_extension_titles_are_visible_text() {
        let mut snapshot = snapshot_with_panes();
        snapshot
            .panes
            .get_mut(&ExtensionId::parse("pane.activity").unwrap())
            .unwrap()
            .title = "\u{1b}[31mActivity".into();
        let model = UiModel::from_snapshot(snapshot);
        assert_eq!(model.selected_title(), Some("\\u{1b}[31mActivity"));
    }

    #[test]
    fn renderer_handles_wide_narrow_and_too_small_terminals() {
        for (width, height) in [(100, 30), (80, 24), (60, 18), (50, 16), (20, 6)] {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).unwrap();
            let mut model = UiModel::from_snapshot(snapshot_with_panes());
            model.set_viewport(width, height);
            terminal
                .draw(|frame| draw(frame, &model, false, None))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            if width < MIN_WIDTH || height < MIN_HEIGHT {
                assert!(text.contains("Terminal too small"));
            } else {
                assert!(text.contains("Activity"));
            }
        }
    }

    #[test]
    fn diagnostic_evidence_remains_readable_at_narrow_terminal_width() {
        let mut snapshot = snapshot_with_panes();
        snapshot
            .panes
            .get_mut(&ExtensionId::parse("pane.activity").unwrap())
            .unwrap()
            .rows = vec![MetricRow {
            label: "Latest diagnostic".into(),
            value: "unsupported_claude_stop_reason · error · harness.claude · session session-123456789"
                .into(),
        }];
        let backend = TestBackend::new(60, 18);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut model = UiModel::from_snapshot(snapshot);
        model.set_viewport(60, 18);
        terminal
            .draw(|frame| draw(frame, &model, false, None))
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("Latest diagnostic"));
        assert!(text.contains("unsupported_claude_stop_reason"));
        assert!(text.contains("session-123456789"));
    }

    #[test]
    fn independently_packaged_pane_renders_generically_at_standard_and_narrow_sizes() {
        let mut snapshot = snapshot_with_panes();
        snapshot.observations.push(Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: "lifecycle-1".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some("session-1".into()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 1,
            kind: ObservationKind::Lifecycle {
                state: "interrupted".into(),
                reason_code: Some("adapter_stopped".into()),
            },
        });
        let pane = LifecyclePane.build_pane(&snapshot).unwrap();
        snapshot
            .panes
            .insert(ExtensionId::parse("pane.example.lifecycle").unwrap(), pane);

        for (width, height) in [(80, 24), (60, 18)] {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).unwrap();
            let mut model = UiModel::from_snapshot(snapshot.clone());
            model.select_next();
            assert_eq!(model.selected_title(), Some("Lifecycle by source"));
            model.set_viewport(width, height);
            terminal
                .draw(|frame| draw(frame, &model, false, None))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(text.contains("Lifecycle by source"));
            assert!(text.contains("harness.fixture"));
            assert!(text.contains("1 total"));
        }
    }

    #[test]
    fn turn_picker_leads_with_human_time_and_safe_owner_without_opaque_keys() {
        let turn = RecordedTurn {
            harness_id: "harness.pi.84696a53dd5da30d7b963bfa8731a852".into(),
            session_id: "7bbdcf41-b1a6-47c0-ad1e-c12cb81ea903".into(),
            turn_id: "a44d1f21-17ec-46ad-9dce-2949e884417a".into(),
            worker_id: None,
            snapshot_id: 9.into(),
            observed_at_unix_ns: 1_700_000_000_000_000_000,
            lifecycle: Some(("completed".into(), None)),
        };
        let labels = workspace::command_center::CatalogLabels::default();
        let mut state = ListState::default().with_selected(Some(0));
        for (width, height) in [(120, 30), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    render_turn_picker(
                        frame,
                        std::slice::from_ref(&turn),
                        &mut state,
                        Some(&labels),
                        frame.area(),
                        "Turns on this page",
                    )
                })
                .unwrap();
            let text = terminal.backend().to_string();
            assert!(
                text.contains(&time_format::timestamp(turn.observed_at_unix_ns)),
                "{text}"
            );
            assert!(text.contains("completed"), "{text}");
            assert!(text.contains("Pi session"), "{text}");
            for key in [&turn.harness_id, &turn.session_id, &turn.turn_id] {
                assert!(!text.contains(key), "leaked {key}: {text}");
            }
        }
    }

    #[test]
    fn turn_chooser_marks_worker_turns_without_exposing_worker_ids() {
        let turn = RecordedTurn {
            harness_id: "harness.pi.84696a53dd5da30d7b963bfa8731a852".into(),
            session_id: "7bbdcf41-b1a6-47c0-ad1e-c12cb81ea903".into(),
            turn_id: "a44d1f21-17ec-46ad-9dce-2949e884417a".into(),
            worker_id: Some("worker-opaque-identifier".into()),
            snapshot_id: 9.into(),
            observed_at_unix_ns: 1_700_000_000_000_000_000,
            lifecycle: Some(("completed".into(), None)),
        };
        let labels = workspace::command_center::CatalogLabels::default();
        let mut state = ListState::default().with_selected(Some(0));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                render_turn_picker(
                    frame,
                    std::slice::from_ref(&turn),
                    &mut state,
                    Some(&labels),
                    frame.area(),
                    "Turns on this page",
                )
            })
            .unwrap();
        let text = terminal.backend().to_string();
        assert!(text.contains("worker"), "{text}");
        for key in [&turn.harness_id, &turn.session_id, &turn.turn_id] {
            assert!(!text.contains(key), "leaked {key}: {text}");
        }
        assert!(!text.contains("worker-opaque-identifier"), "{text}");
    }

    #[test]
    fn selected_session_trace_tables_keep_linked_operation_targets() {
        let mut snapshot = snapshot_with_panes();
        let id = ExtensionId::parse("session-traces").unwrap();
        snapshot.panes.insert(
            id.clone(),
            PaneModel {
                title: "Traces".into(),
                rows: vec![MetricRow {
                    label: "Scope".into(),
                    value: "Explicit links to the selected session".into(),
                }],
            },
        );
        let mut model = UiModel::from_snapshot(snapshot);
        model.selected = model.panes.len() - 1;
        let mut table = EvidenceSpec {
            title: "Traces · Selected session",
            inspector: "Execution tree",
            columns: &[("Root result", 3)],
            empty: "No trace evidence explicitly linked to this session.",
        }
        .table(vec![EvidenceRow {
            cells: vec!["ok".into()],
            details: vec![MetricRow {
                label: "Owner".into(),
                value: "Codex session".into(),
            }],
        }]);
        table.operation_targets = vec![vec![TraceOperationTarget {
            trace_id: "trace".into(),
            span_id: "span".into(),
            source_id: "harness.codex".into(),
            session_id: "session".into(),
            worker_id: None,
            turn_id: None,
            operation_id: "operation".into(),
        }]];
        model.evidence.insert(id, table);
        assert_eq!(
            model
                .selected_trace_operation_targets()
                .map(<[TraceOperationTarget]>::len),
            Some(1)
        );
        let id = model.selected_evidence_id().unwrap();
        model.evidence.get_mut(&id).unwrap().references = vec![vec![MetricRow {
            label: "Trace".into(),
            value: "trace-id".into(),
        }]];
        assert_eq!(model.toggle_references(), Some(true));
        assert!(model.selected_evidence().unwrap().show_references);
        assert_eq!(model.toggle_references(), Some(false));
        model.set_viewport(80, 24);
        assert!(model.evidence_key(KeyCode::Enter));
        let row = model.evidence_actual_row();
        assert!(model.evidence_inspection.is_some());
        assert!(model.evidence_key(KeyCode::PageDown));
        let offset = model
            .evidence_inspection
            .as_ref()
            .map(evidence_view::Inspection::offset);
        assert_eq!(
            model
                .evidence_inspection
                .as_ref()
                .map(evidence_view::Inspection::offset),
            offset
        );
        assert!(model.evidence_key(KeyCode::Char('#')));
        assert!(model.selected_evidence().unwrap().show_references);
        assert!(model.evidence_inspection.is_some());
        assert_eq!(model.evidence_actual_row(), row);
        assert_eq!(
            model
                .evidence_inspection
                .as_ref()
                .map(evidence_view::Inspection::offset),
            offset
        );
        assert!(model.evidence_key(KeyCode::Esc));
        assert!(model.evidence_inspection.is_none());
        assert_eq!(model.evidence_actual_row(), row);
        assert_eq!(model.toggle_references(), Some(false));
    }
}
