//! Live and saved decision-home page assembly.
//!
//! This module extends the bounded saved-history reader with the exact owner
//! model used by the decision Home:
//!
//! - the initial page keeps the existing 24-session / 500-observation bounds;
//! - every loaded session is projected for its session owner and for each
//!   recorded worker owner, so ordinary working/completed workers and finished
//!   sessions appear even when no failure or wait exists;
//! - the exception reduction feeds the shared priority reducer, which
//!   deduplicates exact owners and keeps collection attention separate;
//! - source coverage, per-owner observation windows, and session continuation
//!   are explicit, so nothing is silently truncated;
//! - the mode (`Live` or `Saved`) is explicit on the page, and detail access
//!   returns typed evidence/verdict/incident references rather than payload
//!   text.
//!
//! All database work happens in [`load_decision_page`], which callers invoke
//! only on the off-thread reader lane. Rendering and polling do no store work.
//! No collection, capture change, native transcript read, route probe or
//! command execution happens here.

#![allow(dead_code)] // Wired into the workspace by the integration owner.
#![allow(clippy::result_large_err)] // Bounded DecisionFailure is part of the page contract.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use agenturm_kernel::decision_delta::{
    DecisionCurrentState, DecisionRevision, DecisionRevisions, DecisionSnapshotCoverage,
    RecoveryIdentity, VerificationGapIdentity,
};
use agenturm_kernel::decision_incidents::{
    DecisionIncident, DecisionIncidentReduction, IncidentResult, IncidentState,
    reduce_decision_incidents,
};
use agenturm_kernel::decision_priority::{
    DecisionPriority, DecisionPriorityReduction, DecisionReason, DecisionTask, MonitorHealth,
    reduce_decision_priorities,
};
use agenturm_kernel::decision_verdict::{
    DecisionCheckChronology, DecisionVerdict, DecisionVerdictReduction, reduce_decision_verdicts,
};
use agenturm_kernel::evidence_contracts::{CaptureCoverage, EvidenceReference};
use agenturm_kernel::exception_candidates::{
    ExceptionCandidate, ExceptionCandidateId, ExceptionCategory, ExceptionKind, ExceptionScope,
    reduce_exception_candidates,
};
use agenturm_kernel::revision_verification::{
    RevisionVerdict, RevisionVerificationReduction, reduce_revision_verification,
};
use agenturm_kernel::turn_lifecycle::TurnLifecycle;
use agenturm_kernel::verification_outcome::OutcomeScopeKey;
use agenturm_kernel::work_summary::{ChangeEvidence, SummaryValue, WorkSummary};
use agenturm_kernel::{
    ExtensionFailure, ExtensionId, ExtensionStage, Observation, ObservationPage,
    ObservationPosition, ObservationQuery, ObservationScope, ReadSnapshot, Snapshot,
    is_lifecycle_state,
};
use agenturm_store::decision_summary::{
    DecisionSummaryQuery, DecisionWindowQuery, MAX_DECISION_LIFECYCLES_PER_SESSION,
};
use agenturm_store::request_index_page::RequestQuery;
use agenturm_store::{SessionKey, SessionPage, SessionPosition, SessionQuery, SessionSummary};
use agenturm_ui::decision_visits::VisitState;
use agenturm_ui::evidence_inbox::decision_copy::{DecisionCopy, DecisionInput};
use agenturm_ui::evidence_inbox::decision_home::{DecisionHomeFacts, DecisionHomeInput};
use agenturm_ui::evidence_inbox::decision_review::{
    DecisionAnswerStatus, DecisionReviewInput, ReviewAttemptInput, ReviewCheckInput,
    ReviewIncidentInput,
};
use agenturm_ui::evidence_inbox::{InboxActionKind, InboxAvailability, InboxCatalog, InboxFilter};
use agenturm_ui::evidence_inbox::{InboxOwner, InboxOwnerKey, InboxRouteLookup, InboxState};
use agenturm_ui::{ProjectOrigin, RecordedSession, RequestEntry, RequestProof, WorkAnchor};

use crate::decision_health::{DecisionHealthLabels, project_decision_health};
use crate::decision_loader::{
    DecisionFailure, DecisionFailureKind, DecisionObservationCursor, DecisionObservationWindow,
    DecisionPageRequest, DecisionSessionCursor, DecisionSourceScope,
};
use crate::decision_visits::{
    DecisionVisits, VisitAckOutcome, VisitCatalog, VisitOwnerLabel, VisitUndoOutcome,
};
use crate::evidence_inbox_page::{
    INBOX_OBSERVATION_LIMIT, MAX_INBOX_SESSIONS, project_label, runtime_label, safe_worker_name,
};
use crate::session_evidence::capture_quality::{
    CaptureDiagnostics, CaptureSourceDiagnostics, project_capture_quality,
};
use crate::session_evidence::decision_brief::{
    BriefIncident, CompletionBriefStatus, ReviewedArtifactMatch, project_completion_brief,
};
use crate::session_evidence::summary::{project_session_summary, project_session_turn_lifecycles};
use crate::{HistoryReader, basic_session_catalog, enrich_session_catalog};

/// Bounded owner expansion per loaded page. Ordinary workers multiply session
/// rows; the bound is disclosed through [`DecisionPageModel::owners_truncated`]
/// and the partial page coverage instead of silently dropping owners.
pub(crate) const MAX_INBOX_OWNERS: usize = 128;

/// Explicit mode of the page being assembled. Saved mode is never presented as
/// live or live-collected evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DecisionPageMode {
    Live,
    Saved,
}

impl DecisionPageMode {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::Saved => "Saved history",
        }
    }

    pub(crate) const fn is_saved(self) -> bool {
        matches!(self, Self::Saved)
    }

    pub(crate) const fn is_live(self) -> bool {
        matches!(self, Self::Live)
    }
}

/// Caller-supplied page request. `mode` is explicit; saved mode is the safe
/// default because this reader always projects retained history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionPageOptions {
    pub mode: DecisionPageMode,
    pub source: DecisionSourceScope,
    pub filter: InboxFilter,
    pub selected_owner: Option<InboxOwnerKey>,
    pub page: DecisionPageRequest,
    /// Explicit recorded-time lower bound for recently finished work. `Some(0)`
    /// includes loaded finished sessions with a recorded finish time; `None`
    /// omits clean finished work while still keeping verification gaps.
    pub recent_finished_cutoff_unix_ns: Option<u64>,
}

impl Default for DecisionPageOptions {
    fn default() -> Self {
        Self::saved()
    }
}

impl DecisionPageOptions {
    pub(crate) fn saved() -> Self {
        Self {
            mode: DecisionPageMode::Saved,
            source: DecisionSourceScope::All,
            filter: InboxFilter::All,
            selected_owner: None,
            page: DecisionPageRequest::Newest,
            recent_finished_cutoff_unix_ns: Some(0),
        }
    }

    pub(crate) fn live() -> Self {
        Self {
            mode: DecisionPageMode::Live,
            ..Self::saved()
        }
    }

    pub(crate) fn with_mode(mut self, mode: DecisionPageMode) -> Self {
        self.mode = mode;
        self
    }

    pub(crate) fn with_source(mut self, source: DecisionSourceScope) -> Self {
        self.source = source;
        self
    }

    pub(crate) fn with_filter(mut self, filter: InboxFilter) -> Self {
        self.filter = filter;
        self
    }

    pub(crate) fn with_selected_owner(mut self, owner: Option<InboxOwnerKey>) -> Self {
        self.selected_owner = owner;
        self
    }

    pub(crate) fn with_page(mut self, page: DecisionPageRequest) -> Self {
        self.page = page;
        self
    }

    pub(crate) fn with_recent_finished_cutoff(mut self, cutoff: Option<u64>) -> Self {
        self.recent_finished_cutoff_unix_ns = cutoff;
        self
    }
}

/// Source coverage state for the bounded loaded page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DecisionSourceState {
    Loaded,
    ReadFailed,
    Empty,
}

impl DecisionSourceState {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Loaded => "Loaded",
            Self::ReadFailed => "Read failed",
            Self::Empty => "No sessions on this page",
        }
    }
}

/// One explicit source row. `source_id` is internal exact routing identity;
/// ordinary views render `runtime` only (never `source_id`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionSourceCoverage {
    pub source_id: String,
    pub runtime: String,
    pub sessions_loaded: usize,
    pub observations_loaded: usize,
    pub observations_truncated: bool,
    pub state: DecisionSourceState,
    pub message: Option<String>,
}

impl DecisionSourceCoverage {
    pub(crate) fn is_partial(&self) -> bool {
        self.state == DecisionSourceState::ReadFailed || self.observations_truncated
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.state == DecisionSourceState::Empty
    }

    pub(crate) fn safe_label(&self) -> &str {
        &self.runtime
    }
}

/// One ranked owner row in priority order, with exact keys kept for routing
/// and safe display strings for rendering. A row exists at most once per
/// exact `(source, session, worker)` owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionRankedOwner {
    pub owner: InboxOwnerKey,
    pub priority: DecisionPriority,
    pub candidate_id: Option<ExceptionCandidateId>,
    pub scope: Option<ExceptionScope>,
    /// Primary plus secondary exact reasons retained by the priority reducer.
    pub reasons: Vec<DecisionReason>,
    pub coverage_incomplete: bool,
    pub reasons_truncated: bool,
    pub task: String,
    pub owner_line: String,
    pub reason: String,
    pub action_label: String,
    pub human_time: String,
    pub lifecycle: Option<String>,
    pub verification: Option<String>,
    pub coverage_note: Option<String>,
}

/// Typed, payload-free reference to the detail route for one queue row.
/// Exact identities are present only for lookup; safe fields are already
/// display-ready and no raw source/session/worker label is synthesized here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionDetailReference {
    pub candidate_id: ExceptionCandidateId,
    pub scope: ExceptionScope,
    pub owner: Option<InboxOwnerKey>,
    pub category: ExceptionCategory,
    pub kind: ExceptionKind,
    pub snapshot_id: Option<ReadSnapshot>,
    pub task: String,
    pub owner_line: String,
    pub reason: String,
    pub action_label: String,
    pub action_kind: InboxActionKind,
    pub human_time: String,
    pub evidence: Vec<EvidenceReference>,
    pub verdict: Option<DecisionVerdict>,
    pub incidents: Vec<DecisionIncident>,
    pub coverage_partial: bool,
}

/// One assembled Home page for a single bounded read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionPageModel {
    pub mode: DecisionPageMode,
    pub state: InboxState,
    pub snapshot_id: ReadSnapshot,
    pub history_identity: Option<String>,
    pub sessions_loaded: usize,
    pub sessions_limit: usize,
    pub sessions_truncated: bool,
    pub next_sessions: Option<DecisionSessionCursor>,
    pub owners_loaded: usize,
    pub owners_limit: usize,
    pub owners_truncated: bool,
    pub observation_windows: Vec<DecisionObservationWindow>,
    pub observations_truncated: bool,
    pub source_failures: Vec<DecisionFailure>,
    pub source_coverage: Vec<DecisionSourceCoverage>,
    pub ranked: Vec<DecisionRankedOwner>,
    pub monitor_health: MonitorHealth,
    pub tasks_truncated: bool,
    pub selected_owner_missing: bool,
    /// True for the bounded indexed summary page: rows and lifecycle facts are
    /// real, but check/verification/incident evidence has not been loaded yet.
    pub evidence_pending: bool,
    pub candidates: Vec<ExceptionCandidate>,
    pub owners: BTreeMap<InboxOwnerKey, InboxOwner>,
    pub change_evidence: BTreeMap<InboxOwnerKey, ChangeEvidence>,
    pub health: agenturm_ui::decision_health::DecisionHealthState,
    pub revision_verification: RevisionVerificationReduction,
    pub verdicts: DecisionVerdictReduction,
    pub incidents: DecisionIncidentReduction,
    details_by_candidate: BTreeMap<ExceptionCandidateId, DecisionDetailReference>,
    details_by_owner: BTreeMap<InboxOwnerKey, ExceptionCandidateId>,
}

impl DecisionPageModel {
    pub(crate) fn mode(&self) -> DecisionPageMode {
        self.mode
    }

    pub(crate) fn is_saved(&self) -> bool {
        self.mode.is_saved()
    }

    pub(crate) fn is_live(&self) -> bool {
        self.mode.is_live()
    }

    pub(crate) fn mode_label(&self) -> &'static str {
        self.mode.label()
    }

    pub(crate) fn has_more_sessions(&self) -> bool {
        self.next_sessions.is_some()
    }

    pub(crate) fn has_more_observations(&self) -> bool {
        self.observations_truncated
            || self
                .observation_windows
                .iter()
                .any(|window| window.has_more)
    }

    pub(crate) fn observation_window(
        &self,
        owner: &InboxOwnerKey,
    ) -> Option<&DecisionObservationWindow> {
        self.observation_windows
            .iter()
            .find(|window| &window.owner == owner)
    }

    pub(crate) fn is_partial(&self) -> bool {
        self.sessions_truncated
            || self.observations_truncated
            || self.owners_truncated
            || !self.source_failures.is_empty()
            || self.tasks_truncated
            || self.evidence_pending
            || self.state.queue().coverage().is_partial()
    }

    pub(crate) fn failed_sources(&self) -> impl Iterator<Item = &DecisionSourceCoverage> {
        self.source_coverage
            .iter()
            .filter(|source| source.state == DecisionSourceState::ReadFailed)
    }

    pub(crate) fn source(&self, source_id: &str) -> Option<&DecisionSourceCoverage> {
        self.source_coverage
            .iter()
            .find(|source| source.source_id == source_id)
    }

    pub(crate) fn selected_owner(&self) -> Option<InboxOwnerKey> {
        let item = self.state.selected_item()?;
        let session_id = item.scope.session_id.clone()?;
        Some(InboxOwnerKey::new(
            item.scope.source_id.as_str(),
            session_id,
            item.scope.worker_id.as_deref(),
        ))
    }

    /// Select the exact owner in the current filter. Returns false when the
    /// owner is absent or hidden by the active filter; selection is unchanged.
    pub(crate) fn select_owner(&mut self, owner: &InboxOwnerKey) -> bool {
        let Some(id) = queue_id_for_owner(&self.state, owner) else {
            return false;
        };
        self.state.select_id(&id)
    }

    pub(crate) fn detail_for_candidate(
        &self,
        id: &ExceptionCandidateId,
    ) -> Option<&DecisionDetailReference> {
        self.details_by_candidate.get(id)
    }

    pub(crate) fn detail_for_owner(
        &self,
        owner: &InboxOwnerKey,
    ) -> Option<&DecisionDetailReference> {
        let id = self.details_by_owner.get(owner)?;
        self.details_by_candidate.get(id)
    }

    pub(crate) fn detail_for_scope(
        &self,
        scope: &ExceptionScope,
    ) -> Option<&DecisionDetailReference> {
        let owner = owner_from_scope(scope)?;
        self.detail_for_owner(&owner)
    }

    pub(crate) fn selected_detail_reference(&self) -> Option<&DecisionDetailReference> {
        let id = self.state.selected_id()?;
        self.detail_for_candidate(id)
    }
}

/// Query the bounded decision roster page with the same pagination,
/// source-scope and snapshot-drift checks used by both full and summary reads.
fn load_decision_roster_page(
    store: &impl HistoryReader,
    options: &DecisionPageOptions,
) -> Result<SessionPage, DecisionFailure> {
    let source_id = options.source.harness_id().map(str::to_owned);
    let page = match &options.page {
        DecisionPageRequest::Newest => {
            let mut query = SessionQuery::latest(MAX_INBOX_SESSIONS);
            query.harness_id = source_id.clone();
            store
                .query_roster_sessions(&query)
                .map_err(|error| page_read_failure(&error, source_id.clone(), None))?
        }
        DecisionPageRequest::AfterSessions(cursor) => {
            if cursor.source != options.source {
                return Err(continuation_mismatch(source_id));
            }
            let expected = cursor.snapshot_id();
            let mut query = SessionQuery::latest(MAX_INBOX_SESSIONS);
            query.harness_id = source_id.clone();
            query.before = Some(cursor.position.clone());
            query.snapshot_id = Some(expected);
            let page = store
                .query_roster_sessions(&query)
                .map_err(|error| page_read_failure(&error, source_id.clone(), Some(expected)))?;
            if page.snapshot_id != expected {
                return Err(snapshot_drift_failure(
                    Some(expected),
                    Some(page.snapshot_id),
                    source_id.clone(),
                ));
            }
            page
        }
    };
    if let Some(next) = &page.next_before
        && next.snapshot_id != page.snapshot_id
    {
        return Err(snapshot_drift_failure(
            Some(page.snapshot_id),
            Some(next.snapshot_id),
            source_id,
        ));
    }
    Ok(page)
}

fn decision_session_summaries(page: &SessionPage) -> BTreeMap<(String, String), SessionSummary> {
    page.sessions
        .iter()
        .cloned()
        .map(|summary| {
            (
                (
                    summary.harness_id.as_str().to_owned(),
                    summary.session_id.clone(),
                ),
                summary,
            )
        })
        .collect()
}

fn decision_next_sessions(
    page: &SessionPage,
    options: &DecisionPageOptions,
    history_identity: Option<&String>,
) -> Option<DecisionSessionCursor> {
    page.next_before
        .as_ref()
        .map(|position: &SessionPosition| DecisionSessionCursor {
            source: options.source.clone(),
            position: position.clone(),
            history_identity: history_identity.cloned(),
        })
}

/// Load one bounded decision page. Call this only from the off-thread reader
/// lane; it performs bounded store reads and pure projections, never UI work.
pub(crate) fn load_decision_page(
    store: &impl HistoryReader,
    db: &Path,
    options: &DecisionPageOptions,
    cancel: &AtomicBool,
) -> Result<DecisionPageModel, DecisionFailure> {
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(None));
    }
    let source_id = options.source.harness_id().map(str::to_owned);
    let mut page = load_decision_roster_page(store, options)?;
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(source_id));
    }
    let snapshot_id = page.snapshot_id;
    let history_identity = store.workspace_history_identity();
    let mut catalog = basic_session_catalog(store, &page);
    enrich_session_catalog(store, db, &mut page, &mut catalog, false, None);
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(source_id));
    }

    let session_summaries = decision_session_summaries(&page);
    let sessions_truncated_by_bound = catalog.sessions.len() > MAX_INBOX_SESSIONS;
    let sessions: Vec<RecordedSession> = catalog
        .sessions
        .into_iter()
        .take(MAX_INBOX_SESSIONS)
        .collect();
    let next_sessions = decision_next_sessions(&page, options, history_identity.as_ref());
    let sessions_truncated = sessions_truncated_by_bound || next_sessions.is_some();

    let (evidence, source_failures) =
        collect_session_observations(store, &sessions, &session_summaries, snapshot_id, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(source_id));
    }
    Ok(assemble_decision_page(
        options,
        snapshot_id,
        history_identity,
        &sessions,
        sessions_truncated,
        next_sessions,
        evidence,
        source_failures,
        false,
    ))
}

/// Load the bounded indexed summary page for the decision Home.
///
/// Rows come from the bounded session catalog, the indexed request summary
/// and recorded lifecycle facts only. Check, verification and incident evidence
/// is explicitly pending (`evidence_pending = true`); nothing is inferred,
/// fabricated or reported as verified/all-clear. Call only from the off-thread
/// reader lane.
pub(crate) fn load_decision_summary_page(
    store: &impl HistoryReader,
    db: &Path,
    options: &DecisionPageOptions,
    cancel: &AtomicBool,
) -> Result<DecisionPageModel, DecisionFailure> {
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(None));
    }
    let source_id = options.source.harness_id().map(str::to_owned);
    let page = if options.page == DecisionPageRequest::Newest
        && options.source == DecisionSourceScope::All
    {
        match store.query_decision_roster_preview(MAX_INBOX_SESSIONS) {
            Ok(Some(page)) => page,
            Ok(None) => load_decision_roster_page(store, options)?,
            Err(error) if is_snapshot_error(&error) => {
                return Err(snapshot_drift_failure(None, None, source_id));
            }
            Err(error) => {
                return Err(page_read_failure(&error, source_id, None));
            }
        }
    } else {
        load_decision_roster_page(store, options)?
    };
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(source_id));
    }
    let snapshot_id = page.snapshot_id;
    let history_identity = store.workspace_history_identity();
    let mut catalog = basic_session_catalog(store, &page);
    enrich_decision_summary_catalog(store, db, &page, &mut catalog);
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(source_id));
    }

    let session_summaries = decision_session_summaries(&page);
    let sessions_truncated_by_bound = catalog.sessions.len() > MAX_INBOX_SESSIONS;
    let sessions: Vec<RecordedSession> = catalog
        .sessions
        .into_iter()
        .take(MAX_INBOX_SESSIONS)
        .collect();
    let next_sessions = decision_next_sessions(&page, options, history_identity.as_ref());
    let sessions_truncated = sessions_truncated_by_bound || next_sessions.is_some();

    let (evidence, source_failures) =
        collect_summary_observations(store, &sessions, &session_summaries, snapshot_id, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(source_id));
    }
    Ok(assemble_decision_page(
        options,
        snapshot_id,
        history_identity,
        &sessions,
        sessions_truncated,
        next_sessions,
        evidence,
        source_failures,
        true,
    ))
}

#[allow(clippy::too_many_arguments)]
fn assemble_decision_page(
    options: &DecisionPageOptions,
    snapshot_id: ReadSnapshot,
    history_identity: Option<String>,
    sessions: &[RecordedSession],
    sessions_truncated: bool,
    next_sessions: Option<DecisionSessionCursor>,
    evidence: Vec<OwnerEvidence>,
    source_failures: Vec<DecisionFailure>,
    evidence_pending: bool,
) -> DecisionPageModel {
    let mut labels = InboxCatalog::default();
    let mut owners_map: BTreeMap<InboxOwnerKey, InboxOwner> = BTreeMap::new();
    let mut health_labels = DecisionHealthLabels::new();
    for row in sessions {
        let runtime = runtime_label(row);
        labels.insert_source(row.harness_id.clone(), runtime.clone());
        health_labels.insert_recorded_session(row);
    }

    let mut summaries: Vec<WorkSummary> = Vec::new();
    let mut lifecycles: Vec<TurnLifecycle> = Vec::new();
    let mut observation_windows: Vec<DecisionObservationWindow> = Vec::new();
    let mut owners_loaded = 0_usize;
    let mut owners_truncated = false;
    let mut all_observations: Vec<Observation> = Vec::new();
    let mut observations_truncated = false;

    for entry in &evidence {
        let row = &entry.row;
        let summary = &entry.session;
        let observations = &entry.observations;
        observations_truncated |= observations.has_more;
        // Home presents one row per exact source/session/worker owner; checks
        // and tool/edit facts from providers are often session-scoped (turn
        // absent) while lifecycle records carry a turn. Normalize the owner
        // view to the owner scope so chronology and verification stay exact
        // to the owner without inventing a turn association. Detailed turn
        // review still uses the original turn-scoped kernel routes.
        all_observations.extend(observations.observations.iter().cloned().map(|mut row| {
            row.identity.turn_id = None;
            row
        }));

        let mut specs = owner_lifecycles(row, summary, observations);
        specs.entry(None).or_insert(None);

        // A loaded window whose rows are all outside the decision kinds
        // (for example a stock usage-only history) cannot be presented as a
        // clean all-clear. Keep coverage explicitly partial so capture
        // attention stays visible instead of claiming no runs need review.
        let loaded_without_decision_evidence =
            !evidence_pending && entry.page_len > 0 && observations.observations.is_empty();
        let session_truncated_for_summary = observations.has_more
            || sessions_truncated
            || evidence_pending
            || loaded_without_decision_evidence;
        for (worker, lifecycle) in specs {
            if owners_loaded >= MAX_INBOX_OWNERS {
                owners_truncated = true;
                continue;
            }
            owners_loaded += 1;
            let owner_key = InboxOwnerKey::new(
                row.harness_id.clone(),
                row.session_id.clone(),
                worker.as_deref(),
            );
            let owner_row = owner_scoped_row(row, worker.as_deref(), lifecycle.as_ref());
            let owner_label = InboxOwner {
                task: owner_task(row),
                project: project_label(row),
                runtime: runtime_label(row),
                worker_name: safe_worker_name(row, worker.as_deref()),
            };
            labels.insert_owner(
                row.harness_id.clone(),
                row.session_id.clone(),
                worker.as_deref(),
                owner_label.clone(),
            );
            owners_map.insert(owner_key.clone(), owner_label);
            let refs_owned: Vec<Observation> = observations
                .observations
                .iter()
                .filter(|observation| {
                    observation.harness_id.as_str() == row.harness_id.as_str()
                        && observation.identity.scope == ObservationScope::Session
                        && observation.identity.session_id.as_deref()
                            == Some(row.session_id.as_str())
                        && clean_optional_ref(observation.identity.worker_id.as_deref())
                            == worker.as_deref()
                })
                .cloned()
                .map(|mut observation| {
                    observation.identity.turn_id = None;
                    observation
                })
                .collect();
            let refs: Vec<&Observation> = refs_owned.iter().collect();
            let summary =
                project_session_summary(&owner_row, &refs, None, session_truncated_for_summary);
            let owner_lifecycles =
                project_session_turn_lifecycles(&owner_row, &refs, session_truncated_for_summary);
            lifecycles.extend(owner_lifecycles);
            summaries.push(summary);
            if !evidence_pending {
                let loaded = if worker.is_none() {
                    entry.page_len
                } else {
                    entry
                        .worker_counts
                        .get(&worker)
                        .copied()
                        .unwrap_or(refs.len())
                };
                observation_windows.push(DecisionObservationWindow {
                    owner: owner_key,
                    loaded,
                    limit: INBOX_OBSERVATION_LIMIT,
                    has_more: observations.has_more,
                    next: entry
                        .older_position
                        .clone()
                        .map(|before| DecisionObservationCursor {
                            owner: InboxOwnerKey::new(
                                row.harness_id.clone(),
                                row.session_id.clone(),
                                worker.as_deref(),
                            ),
                            snapshot_id: observations.snapshot_id,
                            before,
                        }),
                });
            }
        }
    }
    // Sort windows deterministically by exact owner while preserving the
    // per-session evidence order for summary/lifecycle projection.
    observation_windows.sort_by(|left, right| left.owner.cmp(&right.owner));

    let source_coverage = build_source_coverage(
        sessions,
        &evidence,
        &source_failures,
        &options.source,
        evidence_pending,
    );

    let mut snapshot_failures = Vec::new();
    let mut capture_sources = Vec::new();
    for failure in &source_failures {
        let Some(kind_source) = failure.source_id.as_deref() else {
            continue;
        };
        let Ok(extension_id) = ExtensionId::parse(kind_source.to_owned()) else {
            continue;
        };
        capture_sources.push(CaptureSourceDiagnostics::new(extension_id.clone()));
        snapshot_failures.push(ExtensionFailure {
            extension_id,
            stage: ExtensionStage::AdmissionRead,
            message: "Saved history source could not be read.".into(),
        });
    }
    for source in &source_coverage {
        if source.state != DecisionSourceState::Empty {
            continue;
        }
        let Ok(extension_id) = ExtensionId::parse(source.source_id.clone()) else {
            continue;
        };
        if !capture_sources
            .iter()
            .any(|existing| existing.source_id == extension_id)
        {
            capture_sources.push(CaptureSourceDiagnostics::new(extension_id));
        }
    }
    let snapshot = Snapshot {
        observations: all_observations,
        observations_truncated: observations_truncated
            || sessions_truncated
            || evidence_pending
            || !source_failures.is_empty(),
        history_snapshot_id: snapshot_id,
        failures: snapshot_failures,
        ..Snapshot::default()
    };
    let diagnostics = CaptureDiagnostics {
        sources: capture_sources,
        collection_truncated: sessions_truncated || owners_truncated || evidence_pending,
        ..CaptureDiagnostics::default()
    };
    let quality = project_capture_quality(&snapshot, &diagnostics);
    let mut captures: Vec<CaptureCoverage> = quality.sources.clone();
    captures.extend(quality.runs.iter().cloned());
    let page_truncated = sessions_truncated
        || observations_truncated
        || owners_truncated
        || !source_failures.is_empty()
        || evidence_pending;
    let health = project_decision_health(&snapshot, &diagnostics, &summaries, &health_labels);
    let mut change_evidence: BTreeMap<InboxOwnerKey, ChangeEvidence> = BTreeMap::new();
    for summary in &summaries {
        let Some(worker_id) = summary
            .scope
            .turn_worker
            .as_ref()
            .and_then(|turn| turn.worker_id.as_deref())
        else {
            continue;
        };
        let owner = InboxOwnerKey::new(
            summary.scope.source_session.source_id.as_str(),
            summary.scope.source_session.session_id.clone(),
            Some(worker_id),
        );
        if let SummaryValue::Known(changes) = &summary.reported_changes
            && let Some(record) = changes.records.last()
        {
            change_evidence.insert(owner, record.evidence);
        }
    }
    // Session scope has no worker id; collect it separately so exact owner
    // labels never borrow a sibling worker's change provenance.
    for summary in &summaries {
        if summary
            .scope
            .turn_worker
            .as_ref()
            .is_some_and(|turn| turn.worker_id.is_some())
        {
            continue;
        }
        let owner = InboxOwnerKey::new(
            summary.scope.source_session.source_id.as_str(),
            summary.scope.source_session.session_id.clone(),
            None,
        );
        if let SummaryValue::Known(changes) = &summary.reported_changes
            && let Some(record) = changes.records.last()
        {
            change_evidence.insert(owner, record.evidence);
        }
    }
    let reduction = reduce_exception_candidates(&summaries, &captures, page_truncated);
    let priority = reduce_decision_priorities(
        &reduction,
        &lifecycles,
        &[],
        options.recent_finished_cutoff_unix_ns,
    );
    let verdicts = reduce_decision_verdicts(
        &snapshot.observations,
        &summaries,
        &captures,
        Some(snapshot_id),
        page_truncated,
    );
    let revision_verification =
        reduce_revision_verification(&snapshot.observations, Some(snapshot_id), page_truncated);
    let observed_refs: Vec<&Observation> = snapshot.observations.iter().collect();
    let incidents = reduce_decision_incidents(&observed_refs, Some(snapshot_id), page_truncated);

    let routes = InboxRouteLookup::default();
    let mut state =
        InboxState::from_reduction(&reduction, &labels, &routes, InboxAvailability::Ready);
    state.set_filter(options.filter);

    let mut selected_owner_missing = false;
    if let Some(selected) = &options.selected_owner {
        match queue_id_for_owner(&state, selected) {
            Some(id) => {
                if !state.select_id(&id) {
                    selected_owner_missing = true;
                }
            }
            None => selected_owner_missing = true,
        }
    }

    let (details_by_candidate, details_by_owner) =
        build_details(&state, snapshot_id, &verdicts, &incidents);
    let ranked = build_ranked(&priority, &details_by_candidate, &details_by_owner);

    DecisionPageModel {
        mode: options.mode,
        state,
        snapshot_id,
        history_identity,
        sessions_loaded: sessions.len(),
        sessions_limit: MAX_INBOX_SESSIONS,
        sessions_truncated,
        next_sessions,
        owners_loaded,
        owners_limit: MAX_INBOX_OWNERS,
        owners_truncated,
        observation_windows,
        observations_truncated,
        source_failures,
        source_coverage,
        ranked,
        monitor_health: priority.monitor_health,
        tasks_truncated: priority.tasks_truncated,
        selected_owner_missing,
        evidence_pending,
        candidates: reduction.candidates,
        owners: owners_map,
        change_evidence,
        health,
        revision_verification,
        verdicts,
        incidents,
        details_by_candidate,
        details_by_owner,
    }
}

/// Convenience entry point for a saved-history page (no live collection).
pub(crate) fn build_saved_page(
    store: &impl HistoryReader,
    db: &Path,
    options: &DecisionPageOptions,
) -> Result<DecisionPageModel, DecisionFailure> {
    let options = options.clone().with_mode(DecisionPageMode::Saved);
    load_decision_page(store, db, &options, &AtomicBool::new(false))
}

/// Convenience entry point for a live page read. This only labels the mode;
/// it never starts collection or probes a native terminal.
pub(crate) fn build_live_page(
    store: &impl HistoryReader,
    db: &Path,
    options: &DecisionPageOptions,
) -> Result<DecisionPageModel, DecisionFailure> {
    let options = options.clone().with_mode(DecisionPageMode::Live);
    load_decision_page(store, db, &options, &AtomicBool::new(false))
}

/// Saved-mode inbox state used by the existing opt-in launch route.
pub(crate) fn build_saved_inbox_state(
    store: &impl HistoryReader,
    db: &Path,
) -> Result<InboxState, DecisionFailure> {
    let options = DecisionPageOptions::saved();
    load_decision_page(store, db, &options, &AtomicBool::new(false)).map(|page| page.state)
}

fn owner_key_for_scope(scope: &ExceptionScope) -> Option<InboxOwnerKey> {
    let session = scope.session_id.as_ref()?.trim();
    if session.is_empty() {
        return None;
    }
    Some(InboxOwnerKey::new(
        scope.source_id.as_str(),
        session.to_owned(),
        scope.worker_id.as_deref(),
    ))
}

fn outcome_scope_for_exception(scope: &ExceptionScope) -> Option<OutcomeScopeKey> {
    let session = scope.session_id.as_ref()?.trim();
    if session.is_empty() {
        return None;
    }
    Some(OutcomeScopeKey {
        source_id: scope.source_id.clone(),
        session_id: session.to_owned(),
        worker_id: scope.worker_id.clone(),
        turn_id: scope.turn_id.clone(),
    })
}

/// Build the typed input for the C5 decision-first Home presenter from the
/// bounded C2 page. Safe owner labels and exact candidate identities stay
/// separate; no raw path/payload text enters the presenter.
pub(crate) fn decision_page_truncated(page: &DecisionPageModel) -> bool {
    page.sessions_truncated
        || page.observations_truncated
        || page.owners_truncated
        || page.tasks_truncated
        || page.evidence_pending
        || !page.source_failures.is_empty()
}

pub(crate) fn decision_home_input(page: &DecisionPageModel) -> DecisionHomeInput {
    let mut input = DecisionHomeInput::new(
        page.state.queue().clone(),
        page.state.availability().clone(),
    );
    for candidate in &page.candidates {
        let owner = owner_key_for_scope(&candidate.scope);
        let mut facts =
            DecisionHomeFacts::new().with_history_truncated(decision_page_truncated(page));
        if let Some(change) = owner
            .as_ref()
            .and_then(|owner| page.change_evidence.get(owner))
        {
            facts = facts.with_change_evidence(*change);
        }
        input = input.with_candidate_facts(candidate.clone(), facts);
    }
    input
        .with_owners(page.owners.clone())
        .with_source_label(page.mode_label())
        .with_history_truncated(decision_page_truncated(page))
        .with_refresh_pending(page.evidence_pending)
}

/// Compact safe Home notice for a recovered attempt. This is shown as a
/// supplementary line, never as a replacement for the primary wait/gap rows.
pub(crate) fn decision_home_notice(page: &DecisionPageModel) -> Option<String> {
    if page.evidence_pending {
        return Some("Evidence check pending · showing indexed summary rows.".into());
    }
    let item = page.state.selected_item()?;
    let scope = outcome_scope_for_exception(&item.scope)?;
    let brief = project_completion_brief(
        &scope,
        &page.verdicts,
        &page.incidents,
        &page.revision_verification,
        None,
        decision_page_truncated(page),
    );
    if !brief.recovered_attempts.is_empty()
        && !matches!(
            brief.status,
            CompletionBriefStatus::LaterChangeWarning | CompletionBriefStatus::Failed
        )
    {
        return Some("Recovered attempt · earlier failed attempt has a linked later pass".into());
    }
    None
}

/// Build one answer-first decision review input per exact visible queue row.
/// This combines C1 completion brief facts, C2 bounded page references and B2
/// plain-language copy. It is safe to send to the UI; technical references are
/// kept only inside the C6 `#` provenance view.
pub(crate) fn decision_reviews(
    page: &DecisionPageModel,
) -> BTreeMap<ExceptionCandidateId, DecisionReviewInput> {
    let mut reviews = BTreeMap::new();
    for item in page.state.queue().items() {
        if page.evidence_pending {
            reviews.insert(
                item.id.clone(),
                pending_review(DecisionReviewInput::from_item(item.clone()), page),
            );
            continue;
        }
        let Some(candidate) = page
            .candidates
            .iter()
            .find(|candidate| candidate.id == item.id)
        else {
            reviews.insert(
                item.id.clone(),
                pending_review(DecisionReviewInput::from_item(item.clone()), page),
            );
            continue;
        };
        let owner = owner_key_for_scope(&item.scope);
        let change = owner
            .as_ref()
            .and_then(|owner| page.change_evidence.get(owner));
        let mut copy_input =
            DecisionInput::new(candidate).with_truncated_history(decision_page_truncated(page));
        if let Some(change) = change {
            copy_input = copy_input.with_change_evidence(*change);
        }
        let copy = DecisionCopy::from_input(&copy_input);
        let Some(scope) = outcome_scope_for_exception(&item.scope) else {
            reviews.insert(
                item.id.clone(),
                pending_review(DecisionReviewInput::from_item(item.clone()), page),
            );
            continue;
        };
        let brief = project_completion_brief(
            &scope,
            &page.verdicts,
            &page.incidents,
            &page.revision_verification,
            None,
            decision_page_truncated(page),
        );
        let status = answer_status(brief.status);
        let fallback = "No live terminal route was verified.";
        let headline = if item.kind == ExceptionKind::PendingRequest {
            format!("{} · {fallback}", item.reason)
        } else if brief.status == CompletionBriefStatus::LaterChangeWarning {
            format!(
                "{} · The later change is not a confirmed write and the pass does not cover it.",
                copy.reason
            )
        } else if !brief.recovered_attempts.is_empty() {
            format!("Recovered attempt · {} · {}", copy.reason, brief.headline)
        } else if matches!(
            brief.status,
            CompletionBriefStatus::LaterChangeWarning
                | CompletionBriefStatus::Failed
                | CompletionBriefStatus::UnknownOrdering
                | CompletionBriefStatus::ConflictingClaims
                | CompletionBriefStatus::PartialCapture
        ) || matches!(
            item.kind,
            ExceptionKind::AgentCompleted | ExceptionKind::AgentCompletedWithStaleCheck
        ) {
            if brief.status == CompletionBriefStatus::LaterChangeWarning {
                format!(
                    "{} · The later change is not a confirmed write and the pass does not cover it.",
                    copy.reason
                )
            } else {
                combine_headline(&brief.headline, &copy.reason)
            }
        } else if matches!(
            item.kind,
            ExceptionKind::AgentFailed
                | ExceptionKind::AgentInterrupted
                | ExceptionKind::RecordedCheckFailed
                | ExceptionKind::RecordedToolFailed
        ) {
            combine_headline(&copy.reason, &brief.headline)
        } else {
            item.reason.clone()
        };
        let recommended = if item.kind == ExceptionKind::PendingRequest
            || brief.next_step.text.trim().is_empty()
        {
            copy.next_step.clone()
        } else {
            brief.next_step.text.clone()
        };
        let mut review = DecisionReviewInput::from_item(item.clone())
            .with_status(status)
            .with_headline(headline)
            .with_recorded_at(item.observed_at_unix_ns)
            .with_recommended_check(None, recommended)
            .with_review_available(item.scope.session_id.is_some())
            .with_work_log_available(item.scope.session_id.is_some())
            .with_coverage(decision_page_truncated(page), Some("bounded history page"));
        if let Some(cause) = &brief.missing_cause {
            review = review.with_missing_cause(cause.kind.label(), cause.explanation.clone());
        }
        review = review.with_checks(brief.checks.iter().map(review_check).collect());
        review = review.with_incidents(brief.incidents.iter().map(review_incident).collect());
        reviews.insert(item.id.clone(), pending_review(review, page));
    }
    reviews
}

/// Summary rows have real lifecycle/pending facts but checks, verification and
/// incidents are still pending. Keep review copy explicitly non-certifying and
/// pending instead of letting a lifecycle-only reduction look complete.
fn pending_review(
    mut review: DecisionReviewInput,
    page: &DecisionPageModel,
) -> DecisionReviewInput {
    if page.evidence_pending {
        review = review
            .with_status(DecisionAnswerStatus::Unverified)
            .with_coverage(true, Some("pending evidence check"))
            .with_checks(Vec::new())
            .with_incidents(Vec::new())
            .with_limitation(
                "Evidence checks are still loading; lifecycle rows come from indexed summaries.",
            );
    }
    review
}

fn combine_headline(primary: &str, secondary: &str) -> String {
    let primary = primary.trim();
    let secondary = secondary.trim();
    if primary.is_empty() {
        return secondary.to_owned();
    }
    if secondary.is_empty() || primary.contains(secondary) {
        return primary.to_owned();
    }
    format!("{primary} · {secondary}")
}

fn answer_status(status: CompletionBriefStatus) -> DecisionAnswerStatus {
    match status {
        CompletionBriefStatus::NoEvidence => DecisionAnswerStatus::NoEvidence,
        CompletionBriefStatus::Failed => DecisionAnswerStatus::Failed,
        CompletionBriefStatus::LaterChangeWarning => DecisionAnswerStatus::LaterChangeWarning,
        CompletionBriefStatus::UnknownOrdering => DecisionAnswerStatus::UnknownOrdering,
        CompletionBriefStatus::ChecksUnsupported => DecisionAnswerStatus::ChecksUnsupported,
        CompletionBriefStatus::PartialCapture => DecisionAnswerStatus::PartialCapture,
        CompletionBriefStatus::NoApplicableCheck => DecisionAnswerStatus::NoApplicableCheck,
        CompletionBriefStatus::ConflictingClaims => DecisionAnswerStatus::ConflictingClaims,
        CompletionBriefStatus::RecordedRevisionPass => DecisionAnswerStatus::RecordedRevisionPass,
        CompletionBriefStatus::Unverified => DecisionAnswerStatus::Unverified,
    }
}

fn review_check(check: &crate::session_evidence::decision_brief::BriefCheck) -> ReviewCheckInput {
    let mut review = ReviewCheckInput::new(
        check.category.clone(),
        check.result,
        check.observed_at_unix_ns,
        check.binding,
    )
    .with_stale(check.stale || check.chronology == DecisionCheckChronology::LaterReportedEdit)
    .with_ordering_unknown(check.ordering_unknown)
    .with_latest(check.latest);
    match &check.artifact_match {
        ReviewedArtifactMatch::Exact { reviewed, .. } => {
            review = review.with_artifact_label(reviewed.label());
        }
        ReviewedArtifactMatch::DifferentRevision {
            linked: Some(linked),
            ..
        } => {
            review = review.with_artifact_label(linked.label());
        }
        _ => {}
    }
    review
}

fn review_incident(incident: &BriefIncident) -> ReviewIncidentInput {
    let attempts = incident
        .later_attempts
        .iter()
        .map(|attempt| {
            ReviewAttemptInput::new(
                attempt.outcome,
                attempt.observed_at_unix_ns,
                attempt.plain_language.clone(),
            )
        })
        .collect();
    ReviewIncidentInput::new(
        incident.state,
        incident.original_outcome,
        incident.original_fact.clone(),
    )
    .with_observed_at(incident.observed_at_unix_ns)
    .with_original_plain_language(incident.plain_language.clone())
    .with_later_attempts(attempts)
    .with_later_attempts_truncated(incident.later_attempts_truncated)
    .with_evidence(incident.evidence.clone())
    .with_evidence_truncated(incident.evidence_truncated)
}

fn visit_catalog(page: &DecisionPageModel) -> VisitCatalog {
    let mut catalog = VisitCatalog::default();
    for (key, owner) in &page.owners {
        catalog.insert_source(key.source_id.clone(), owner.runtime.clone());
        catalog.insert_owner(
            key.source_id.clone(),
            key.session_id.clone(),
            key.worker_id.as_deref(),
            VisitOwnerLabel::new(
                owner.task.clone(),
                owner.project.clone(),
                owner.runtime.clone(),
                owner.worker_name.clone(),
            ),
        );
    }
    catalog
}

/// Project the bounded page into the A7 current-view input for C3 while-away
/// comparisons. Stable sequence uses the durable read watermark; no wall
/// clock or title participates.
pub(crate) fn decision_current_state(page: &DecisionPageModel) -> DecisionCurrentState {
    let sequence = page.snapshot_id.watermark();
    let mut revisions = DecisionRevisions::default();
    for candidate in &page.candidates {
        let revision = DecisionRevision::from_exception_candidate(candidate, sequence);
        match candidate.kind {
            ExceptionKind::PendingRequest => revisions.new_waits.push(revision),
            ExceptionKind::AgentCompleted
            | ExceptionKind::AgentCompletedWithStaleCheck
            | ExceptionKind::AgentFailed
            | ExceptionKind::AgentInterrupted
            | ExceptionKind::RecordedCheckFailed
            | ExceptionKind::RecordedToolFailed => revisions.finishes.push(revision),
            ExceptionKind::AgentRunning
            | ExceptionKind::IncompleteSummaryCoverage
            | ExceptionKind::IncompleteCaptureCoverage => {}
        }
    }
    for incident in &page.incidents.incidents {
        if incident.state != IncidentState::Recovered {
            continue;
        }
        for attempt in &incident.later_attempts {
            if attempt.outcome != IncidentResult::Passed {
                continue;
            }
            let Some(identity) =
                RecoveryIdentity::from_fact(&attempt.fact, attempt.fact.operation_id.clone())
            else {
                continue;
            };
            revisions.recoveries.push(DecisionRevision::new(
                identity,
                sequence,
                u64::from(attempt.fact.revision),
                attempt.observed_at_unix_ns,
            ));
        }
    }
    for scope in &page.revision_verification.scopes {
        if matches!(scope.verdict, RevisionVerdict::PassedForRecordedRevision) {
            continue;
        }
        let identity = VerificationGapIdentity::new(
            scope.scope.clone(),
            scope.checks.first().map(|check| check.key.clone()),
            scope.verdict,
            scope.coverage.reasons.first().copied(),
        );
        revisions.verification_gaps.push(DecisionRevision::new(
            identity,
            sequence,
            0,
            Some(scope.last_observed_at_unix_ns),
        ));
    }
    DecisionCurrentState {
        history_identity: page
            .history_identity
            .clone()
            .unwrap_or_else(|| "unavailable".into()),
        snapshot_id: page.snapshot_id,
        coverage: DecisionSnapshotCoverage {
            page_truncated: decision_page_truncated(page),
            collection_truncated: page.sessions_truncated
                || page.observations_truncated
                || page.owners_truncated
                || page.tasks_truncated
                || page.evidence_pending,
            history_partial: decision_page_truncated(page),
            retained_floor_sequence: None,
        },
        revisions,
    }
}

/// Read-only While-away summary for Home. On a live first visit with no
/// displayed changes the current baseline is recorded once (never clearing
/// changes or altering evidence) so the next new arrival can be shown as new.
pub(crate) fn decision_visit_state(page: &DecisionPageModel, db: &Path) -> Option<VisitState> {
    let current = decision_current_state(page);
    let catalog = visit_catalog(page);
    let visits = DecisionVisits::open(db).ok()?;
    let state = visits.state(&current, &catalog);
    if state.coverage.status == agenturm_kernel::decision_delta::DecisionDeltaStatus::FirstVisit
        && state.availability.is_ready()
        && state.counts.total() == 0
    {
        let request = agenturm_ui::decision_visits::VisitActionRequest {
            scope: agenturm_ui::decision_visits::VisitAckScope::DisplayedChanges,
            displayed: state.displayed.clone(),
        };
        if let VisitAckOutcome::Applied { state, .. } =
            visits.acknowledge(&request, &current, &catalog)
        {
            return Some(state);
        }
    }
    Some(state)
}

pub(crate) fn decision_visit_ack(
    page: &DecisionPageModel,
    db: &Path,
    request: &agenturm_ui::decision_visits::VisitActionRequest,
) -> Option<VisitState> {
    let current = decision_current_state(page);
    let catalog = visit_catalog(page);
    let visits = DecisionVisits::open(db).ok()?;
    let state = match visits.acknowledge(request, &current, &catalog) {
        VisitAckOutcome::Applied { state, .. }
        | VisitAckOutcome::Stale { state, .. }
        | VisitAckOutcome::Rejected { state, .. }
        | VisitAckOutcome::ReadOnly { state }
        | VisitAckOutcome::Damaged { state }
        | VisitAckOutcome::Unavailable { state } => state,
    };
    Some(state)
}

pub(crate) fn decision_visit_undo(
    page: &DecisionPageModel,
    db: &Path,
    request: &agenturm_ui::decision_visits::VisitUndoRequest,
) -> Option<VisitState> {
    let current = decision_current_state(page);
    let catalog = visit_catalog(page);
    let visits = DecisionVisits::open(db).ok()?;
    let state = match visits.undo(request, &current, &catalog) {
        VisitUndoOutcome::Applied { state, .. }
        | VisitUndoOutcome::Stale { state, .. }
        | VisitUndoOutcome::NotFound { state }
        | VisitUndoOutcome::ReadOnly { state }
        | VisitUndoOutcome::Damaged { state }
        | VisitUndoOutcome::Unavailable { state } => state,
    };
    Some(state)
}

struct OwnerEvidence {
    row: RecordedSession,
    session: SessionSummary,
    observations: ObservationPage,
    /// Visible current-revision rows in the bounded observation page (before
    /// decision-kind filtering). Preserves observation-window and coverage
    /// counts from the full read contract.
    page_len: usize,
    /// Explicit continuation position for the bounded observation page. The
    /// filtered decision rows may no longer start with the oldest page row.
    older_position: Option<ObservationPosition>,
    /// Exact worker row counts within the bounded full page, when the batched
    /// store read supplied them.
    worker_counts: BTreeMap<Option<String>, usize>,
}

fn read_session_observations(
    store: &impl HistoryReader,
    row: &RecordedSession,
    snapshot_id: ReadSnapshot,
) -> Result<ObservationPage, String> {
    let query = ObservationQuery {
        harness_id: Some(row.harness_id.clone()),
        session_id: Some(row.session_id.clone()),
        before: None,
        snapshot_id: Some(snapshot_id),
        limit: INBOX_OBSERVATION_LIMIT,
    };
    match store.query_review_history(&query, None, None) {
        Ok(Some(page)) => Ok(page),
        Ok(None) => store.query_observations(&query),
        Err(error) => Err(error),
    }
}

fn collect_session_observations_per_session(
    store: &impl HistoryReader,
    sessions: &[RecordedSession],
    session_summaries: &BTreeMap<(String, String), SessionSummary>,
    snapshot_id: ReadSnapshot,
    cancel: &AtomicBool,
) -> Result<(Vec<OwnerEvidence>, Vec<DecisionFailure>), DecisionFailure> {
    let mut evidence = Vec::new();
    let mut failures = BTreeMap::<String, DecisionFailure>::new();
    for row in sessions {
        if cancel.load(Ordering::Acquire) {
            return Err(cancelled_failure(None));
        }
        if failures.contains_key(&row.harness_id) {
            continue;
        }
        let key = (row.harness_id.clone(), row.session_id.clone());
        let Some(session) = session_summaries.get(&key).cloned() else {
            continue;
        };
        match read_session_observations(store, row, snapshot_id) {
            Ok(page) => {
                if page.snapshot_id != snapshot_id {
                    return Err(snapshot_drift_failure(
                        Some(snapshot_id),
                        Some(page.snapshot_id),
                        Some(row.harness_id.clone()),
                    ));
                }
                let page_len = page.observations.len();
                let older_position = page.older_position();
                evidence.push(OwnerEvidence {
                    row: row.clone(),
                    session,
                    observations: page,
                    page_len,
                    older_position,
                    worker_counts: BTreeMap::new(),
                });
            }
            Err(error) if is_snapshot_error(&error) => {
                return Err(snapshot_drift_failure(
                    Some(snapshot_id),
                    None,
                    Some(row.harness_id.clone()),
                ));
            }
            Err(_) => {
                failures.insert(
                    row.harness_id.clone(),
                    source_read_failure(Some(row.harness_id.clone()), Some(runtime_label(row))),
                );
            }
        }
    }
    Ok((evidence, failures.into_values().collect()))
}

fn collect_session_observations(
    store: &impl HistoryReader,
    sessions: &[RecordedSession],
    session_summaries: &BTreeMap<(String, String), SessionSummary>,
    snapshot_id: ReadSnapshot,
    cancel: &AtomicBool,
) -> Result<(Vec<OwnerEvidence>, Vec<DecisionFailure>), DecisionFailure> {
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(None));
    }
    let query = DecisionWindowQuery {
        sessions: sessions
            .iter()
            .map(|row| SessionKey {
                harness_id: row.harness_id.clone(),
                session_id: row.session_id.clone(),
            })
            .collect(),
        snapshot_id: Some(snapshot_id),
        limit: INBOX_OBSERVATION_LIMIT,
    };
    match store.query_decision_observation_window(&query) {
        Ok(Some(page)) => {
            if cancel.load(Ordering::Acquire) {
                return Err(cancelled_failure(None));
            }
            if page.snapshot_id != snapshot_id {
                return Err(snapshot_drift_failure(
                    Some(snapshot_id),
                    Some(page.snapshot_id),
                    None,
                ));
            }
            let mut windows: BTreeMap<(String, String), _> = page
                .sessions
                .into_iter()
                .map(|window| {
                    (
                        (window.harness_id.clone(), window.session_id.clone()),
                        window,
                    )
                })
                .collect();
            let mut evidence = Vec::new();
            for row in sessions {
                if cancel.load(Ordering::Acquire) {
                    return Err(cancelled_failure(None));
                }
                let key = (row.harness_id.clone(), row.session_id.clone());
                let Some(session) = session_summaries.get(&key).cloned() else {
                    continue;
                };
                let (observations, has_more, loaded, older_position, worker_counts) =
                    match windows.remove(&key) {
                        Some(window) => (
                            window.observations,
                            window.has_more,
                            window.loaded,
                            window.oldest_page,
                            window.worker_counts,
                        ),
                        None => (Vec::new(), false, 0, None, BTreeMap::new()),
                    };
                evidence.push(OwnerEvidence {
                    row: row.clone(),
                    session,
                    observations: ObservationPage {
                        observations,
                        has_more,
                        snapshot_id,
                    },
                    page_len: loaded,
                    older_position,
                    worker_counts,
                });
            }
            Ok((evidence, Vec::new()))
        }
        Ok(None) => collect_session_observations_per_session(
            store,
            sessions,
            session_summaries,
            snapshot_id,
            cancel,
        ),
        Err(error) if is_snapshot_error(&error) => {
            Err(snapshot_drift_failure(Some(snapshot_id), None, None))
        }
        // Keep the existing per-source failure isolation path for a batched
        // read failure instead of turning one source fault into a page fault.
        Err(_) => collect_session_observations_per_session(
            store,
            sessions,
            session_summaries,
            snapshot_id,
            cancel,
        ),
    }
}

fn collect_summary_observations(
    store: &impl HistoryReader,
    sessions: &[RecordedSession],
    session_summaries: &BTreeMap<(String, String), SessionSummary>,
    snapshot_id: ReadSnapshot,
    cancel: &AtomicBool,
) -> Result<(Vec<OwnerEvidence>, Vec<DecisionFailure>), DecisionFailure> {
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_failure(None));
    }
    let query = DecisionSummaryQuery {
        sessions: sessions
            .iter()
            .map(|row| SessionKey {
                harness_id: row.harness_id.clone(),
                session_id: row.session_id.clone(),
            })
            .collect(),
        snapshot_id: Some(snapshot_id),
        lifecycle_limit: MAX_DECISION_LIFECYCLES_PER_SESSION,
    };
    if query.sessions.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let lifecycles = match store.query_decision_summary(&query) {
        Ok(Some(page)) => {
            if cancel.load(Ordering::Acquire) {
                return Err(cancelled_failure(None));
            }
            if page.snapshot_id != snapshot_id {
                return Err(snapshot_drift_failure(
                    Some(snapshot_id),
                    Some(page.snapshot_id),
                    None,
                ));
            }
            page.sessions
                .into_iter()
                .map(|session| ((session.harness_id, session.session_id), session.lifecycles))
                .collect::<BTreeMap<_, _>>()
        }
        Ok(None) => BTreeMap::new(),
        Err(error) if is_snapshot_error(&error) => {
            return Err(snapshot_drift_failure(Some(snapshot_id), None, None));
        }
        Err(_) => return Err(source_read_failure(None, None)),
    };
    let mut lifecycles = lifecycles;
    let mut evidence = Vec::new();
    for row in sessions {
        if cancel.load(Ordering::Acquire) {
            return Err(cancelled_failure(None));
        }
        let key = (row.harness_id.clone(), row.session_id.clone());
        let Some(session) = session_summaries.get(&key).cloned() else {
            continue;
        };
        let observations = lifecycles.remove(&key).unwrap_or_default();
        let page_len = observations.len();
        evidence.push(OwnerEvidence {
            row: row.clone(),
            session,
            observations: ObservationPage {
                observations,
                has_more: false,
                snapshot_id,
            },
            page_len,
            older_position: None,
            worker_counts: BTreeMap::new(),
        });
    }
    Ok((evidence, Vec::new()))
}

/// Enrich a summary catalog with bounded indexed/task metadata without reading
/// observation history. Pending requests are read once in a bounded page;
/// titles and project roots reuse the existing ledger contracts.
fn enrich_decision_summary_catalog(
    store: &impl HistoryReader,
    db: &Path,
    page: &SessionPage,
    catalog: &mut agenturm_ui::SessionCatalog,
) {
    if page.sessions.is_empty() {
        return;
    }
    const SUMMARY_PENDING_LIMIT: usize = 200;
    let history_identity = store.workspace_history_identity();
    let proof = RequestProof {
        snapshot_id: page.snapshot_id,
        history_identity,
    };
    let mut pending_entries = Vec::<RequestEntry>::new();
    let mut pending_status_known = false;
    let query = RequestQuery {
        source_id: None,
        session_id: None,
        snapshot_id: Some(page.snapshot_id),
        after: None,
        limit: SUMMARY_PENDING_LIMIT,
    };
    match store.query_pending_requests(&query) {
        Ok(Some(pending)) if pending.snapshot_id == page.snapshot_id => {
            pending_status_known = !pending.partial && pending.next.is_none();
            pending_entries.extend(pending.pending.into_iter().map(|row| {
                let owner = WorkAnchor {
                    source: row.owner.harness_id.as_str().to_owned(),
                    session: row.owner.session_id,
                    worker: row.owner.worker_id,
                    turn: row.owner.turn_id,
                };
                RequestEntry {
                    owner,
                    event_id: row.event_id,
                    revision: row.revision,
                    timestamp: row.timestamp,
                    reason: row.reason,
                    kind: Some(row.kind),
                    command: None,
                    seen: false,
                    proof: proof.clone(),
                }
            }));
        }
        Ok(Some(_)) | Ok(None) | Err(_) => {}
    }
    if !pending_entries.is_empty() {
        match store.workspace_ledger(db) {
            Ok(ledger) => {
                if crate::cockpit_workflows::apply_seen(&ledger, &mut pending_entries).is_err() {
                    pending_status_known = false;
                }
            }
            Err(_) => pending_status_known = false,
        }
    }
    let mut pending_by_session: BTreeMap<(String, String), Vec<RequestEntry>> = BTreeMap::new();
    for entry in pending_entries {
        pending_by_session
            .entry((entry.owner.source.clone(), entry.owner.session.clone()))
            .or_default()
            .push(entry);
    }
    let mut titles = crate::session_titles::load(store, db, page);
    let mut projects = crate::session_projects::load(store.session_title_store(), db, page);
    for (row, session) in catalog.sessions.iter_mut().zip(&page.sessions) {
        let key = crate::native_session_context::SessionKey::for_page_session(session);
        row.task_title = titles.remove(&key).map(String::into_boxed_str);
        if let Some(path) = projects.remove(&key) {
            row.project_path = Some(path.into_boxed_str());
            row.project_origin = Some(ProjectOrigin::OperatorTaskWorkspace);
        }
        row.pending_requests = pending_by_session
            .remove(&(row.harness_id.clone(), row.session_id.clone()))
            .unwrap_or_default();
        row.pending_status_known = pending_status_known;
        row.review_status_known = false;
        row.reviewed = false;
    }
}

#[derive(Clone, Debug)]
struct LifecycleMeta {
    state: String,
    reason_code: Option<String>,
    turn_id: Option<String>,
    observed_at: u64,
    event_id: Option<String>,
    revision: Option<u32>,
}

impl LifecycleMeta {
    fn order(&self) -> (u64, bool, &str, u32) {
        (
            self.observed_at,
            self.event_id.is_some(),
            self.event_id.as_deref().unwrap_or(""),
            self.revision.unwrap_or(0),
        )
    }
}

fn owner_lifecycles(
    row: &RecordedSession,
    summary: &SessionSummary,
    observations: &ObservationPage,
) -> BTreeMap<Option<String>, Option<LifecycleMeta>> {
    let mut specs: BTreeMap<Option<String>, Option<LifecycleMeta>> = BTreeMap::new();
    note_owner(&mut specs, row.worker_id.as_deref());
    for failure in &row.worker_failures {
        note_owner(&mut specs, Some(failure.worker_id.as_str()));
    }
    for request in &row.pending_requests {
        if request.owner.source == row.harness_id && request.owner.session == row.session_id {
            note_owner(&mut specs, request.owner.worker.as_deref());
        }
    }
    if let Some(life) = &summary.lifecycle {
        note_owner(&mut specs, life.worker_id.as_deref());
        apply_lifecycle_meta(
            &mut specs,
            life.worker_id.as_deref(),
            LifecycleMeta {
                state: life.state.clone(),
                reason_code: life.reason_code.clone(),
                turn_id: clean_optional_ref(life.turn_id.as_deref()).map(str::to_owned),
                observed_at: life.observed_at_unix_ns,
                event_id: None,
                revision: None,
            },
        );
    }
    for life in &summary.worker_lifecycles {
        note_owner(&mut specs, life.worker_id.as_deref());
        apply_lifecycle_meta(
            &mut specs,
            life.worker_id.as_deref(),
            LifecycleMeta {
                state: life.state.clone(),
                reason_code: life.reason_code.clone(),
                turn_id: clean_optional_ref(life.turn_id.as_deref()).map(str::to_owned),
                observed_at: life.observed_at_unix_ns,
                event_id: None,
                revision: None,
            },
        );
    }

    // Apply newest revision per event before discovering ordinary owners, so a
    // corrected record cannot leave a stale worker behind.
    let mut latest: BTreeMap<(&str, &str), &Observation> = BTreeMap::new();
    for observation in &observations.observations {
        if observation.harness_id.as_str() != row.harness_id.as_str() {
            continue;
        }
        let current = latest
            .entry((
                observation.harness_id.as_str(),
                observation.event_id.as_str(),
            ))
            .or_insert(observation);
        if observation.revision > current.revision {
            *current = observation;
        }
    }
    let mut rows: Vec<&Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|observation| {
        (
            observation.observed_at_unix_ns,
            observation.harness_id.as_str(),
            observation.event_id.as_str(),
            observation.revision,
        )
    });
    for observation in rows {
        if observation.identity.scope != ObservationScope::Session
            || observation.identity.session_id.as_deref() != Some(row.session_id.as_str())
        {
            continue;
        }
        let worker = clean_optional_ref(observation.identity.worker_id.as_deref());
        note_owner(&mut specs, worker);
        if let agenturm_kernel::ObservationKind::Lifecycle { state, reason_code } =
            &observation.kind
            && is_lifecycle_state(state)
        {
            apply_lifecycle_meta(
                &mut specs,
                worker,
                LifecycleMeta {
                    state: state.clone(),
                    reason_code: reason_code.clone(),
                    turn_id: clean_optional_ref(observation.identity.turn_id.as_deref())
                        .map(str::to_owned),
                    observed_at: observation.observed_at_unix_ns,
                    event_id: Some(observation.event_id.clone()),
                    revision: Some(observation.revision),
                },
            );
        }
    }
    specs
}

fn note_owner(specs: &mut BTreeMap<Option<String>, Option<LifecycleMeta>>, worker: Option<&str>) {
    let worker = clean_optional_ref(worker).map(str::to_owned);
    specs.entry(worker).or_insert(None);
}

fn apply_lifecycle_meta(
    specs: &mut BTreeMap<Option<String>, Option<LifecycleMeta>>,
    worker: Option<&str>,
    candidate: LifecycleMeta,
) {
    let worker = clean_optional_ref(worker).map(str::to_owned);
    let slot = specs.entry(worker).or_insert(None);
    let replace = match slot {
        None => true,
        Some(current) => candidate.order() > current.order(),
    };
    if replace {
        *slot = Some(candidate);
    }
}

fn owner_scoped_row(
    base: &RecordedSession,
    worker: Option<&str>,
    lifecycle: Option<&LifecycleMeta>,
) -> RecordedSession {
    let mut row = base.clone();
    row.worker_id = worker.map(str::to_owned);
    let base_matches_owner = base.worker_id.as_deref() == worker;
    // Owner rows are keyed by source/session/worker; keep the Home projection
    // turn-free so provider session-scoped checks can join the owner lifecycle.
    row.turn_id = None;
    if let Some(meta) = lifecycle {
        row.state = Some(meta.state.clone());
        row.reason = meta.reason_code.clone();
    } else if !base_matches_owner {
        // A worker's lifecycle never becomes the main-session lifecycle.
        row.state = None;
        row.reason = None;
    }
    row.pending_requests = base
        .pending_requests
        .iter()
        .filter(|entry| {
            entry.owner.source == base.harness_id
                && entry.owner.session == base.session_id
                && clean_optional_ref(entry.owner.worker.as_deref()) == worker
        })
        .cloned()
        .collect();
    row
}

fn owner_task(row: &RecordedSession) -> Option<String> {
    row.task_title
        .as_deref()
        .map(agenturm_ui::human_task_title)
        .map(str::to_owned)
}

fn build_source_coverage(
    sessions: &[RecordedSession],
    evidence: &[OwnerEvidence],
    source_failures: &[DecisionFailure],
    requested: &DecisionSourceScope,
    evidence_pending: bool,
) -> Vec<DecisionSourceCoverage> {
    let mut coverage: BTreeMap<String, DecisionSourceCoverage> = BTreeMap::new();
    for row in sessions {
        coverage
            .entry(row.harness_id.clone())
            .or_insert_with(|| DecisionSourceCoverage {
                source_id: row.harness_id.clone(),
                runtime: runtime_label(row),
                sessions_loaded: 0,
                observations_loaded: 0,
                observations_truncated: false,
                state: DecisionSourceState::Loaded,
                message: None,
            })
            .sessions_loaded += 1;
    }
    for entry in evidence {
        if let Some(source) = coverage.get_mut(&entry.row.harness_id) {
            source.observations_loaded += entry.page_len;
            source.observations_truncated |= entry.observations.has_more;
        }
    }
    if evidence_pending {
        for source in coverage.values_mut() {
            if source.state == DecisionSourceState::Loaded {
                source.observations_truncated = true;
                source.message =
                    Some("Evidence check pending; indexed lifecycle facts only.".into());
            }
        }
    }
    for failure in source_failures {
        let Some(source_id) = failure.source_id.clone() else {
            continue;
        };
        let source = coverage
            .entry(source_id.clone())
            .or_insert_with(|| DecisionSourceCoverage {
                source_id,
                runtime: failure
                    .runtime
                    .clone()
                    .unwrap_or_else(|| "Unknown runtime".into()),
                sessions_loaded: 0,
                observations_loaded: 0,
                observations_truncated: false,
                state: DecisionSourceState::Loaded,
                message: None,
            });
        source.state = DecisionSourceState::ReadFailed;
        source.message = Some(failure.message.clone());
    }
    if let DecisionSourceScope::One(source_id) = requested
        && !coverage.contains_key(source_id)
    {
        coverage.insert(
            source_id.clone(),
            DecisionSourceCoverage {
                source_id: source_id.clone(),
                runtime: "Unknown runtime".into(),
                sessions_loaded: 0,
                observations_loaded: 0,
                observations_truncated: false,
                state: DecisionSourceState::Empty,
                message: Some("No recorded sessions in the loaded page.".into()),
            },
        );
    }
    coverage.into_values().collect()
}

fn build_details(
    state: &InboxState,
    snapshot_id: ReadSnapshot,
    verdicts: &DecisionVerdictReduction,
    incidents: &DecisionIncidentReduction,
) -> (
    BTreeMap<ExceptionCandidateId, DecisionDetailReference>,
    BTreeMap<InboxOwnerKey, ExceptionCandidateId>,
) {
    let mut by_candidate = BTreeMap::new();
    let mut by_owner: BTreeMap<InboxOwnerKey, ExceptionCandidateId> = BTreeMap::new();
    let mut owner_category: BTreeMap<InboxOwnerKey, ExceptionCategory> = BTreeMap::new();
    for item in state.queue().items() {
        let scope_key = outcome_scope(&item.scope);
        let verdict = scope_key
            .as_ref()
            .and_then(|scope| verdicts.scope(scope))
            .cloned();
        let mut evidence = item.evidence.clone();
        if let Some(verdict) = &verdict {
            for reference in &verdict.evidence_refs {
                if !evidence.contains(reference) && evidence.len() < 32 {
                    evidence.push(reference.clone());
                }
            }
        }
        let incidents_for_owner: Vec<DecisionIncident> = incidents
            .incidents
            .iter()
            .filter(|incident| incident_matches_scope(incident, &item.scope))
            .cloned()
            .collect();
        let owner = owner_from_scope(&item.scope);
        let detail = DecisionDetailReference {
            candidate_id: item.id.clone(),
            scope: item.scope.clone(),
            owner: owner.clone(),
            category: item.category,
            kind: item.kind,
            snapshot_id: item.snapshot_id.or(Some(snapshot_id)),
            task: item.task.clone(),
            owner_line: item.owner.clone(),
            reason: item.reason.clone(),
            action_label: item.action.label.clone(),
            action_kind: item.action.kind,
            human_time: item.human_time.clone(),
            evidence,
            verdict,
            incidents: incidents_for_owner,
            coverage_partial: item.coverage_partial,
        };
        by_candidate.insert(item.id.clone(), detail);
        if let Some(owner) = owner {
            let replace = match owner_category.get(&owner) {
                None => true,
                Some(ExceptionCategory::CollectionAttention) => {
                    item.category != ExceptionCategory::CollectionAttention
                }
                Some(_) => false,
            };
            if replace {
                owner_category.insert(owner.clone(), item.category);
                by_owner.insert(owner, item.id.clone());
            }
        }
    }
    (by_candidate, by_owner)
}

fn build_ranked(
    priority: &DecisionPriorityReduction,
    details_by_candidate: &BTreeMap<ExceptionCandidateId, DecisionDetailReference>,
    details_by_owner: &BTreeMap<InboxOwnerKey, ExceptionCandidateId>,
) -> Vec<DecisionRankedOwner> {
    let mut ranked: Vec<DecisionRankedOwner> = Vec::new();
    let mut seen: BTreeSet<InboxOwnerKey> = BTreeSet::new();
    for task in &priority.tasks {
        let owner = owner_from_decision_task(task);
        if !seen.insert(owner.clone()) {
            continue;
        }
        let detail = details_by_owner
            .get(&owner)
            .and_then(|id| details_by_candidate.get(id));
        let candidate_id = task
            .primary_reason
            .candidate_id
            .clone()
            .or_else(|| detail.map(|detail| detail.candidate_id.clone()));
        ranked.push(ranked_from_task(task, owner, candidate_id, detail));
    }
    // Keep the priority order stable while preserving the reducer's order
    // within a priority.
    ranked.sort_by_key(|row| row.priority.rank());
    let mut unique = BTreeSet::new();
    ranked.retain(|row| unique.insert(row.owner.clone()));
    ranked
}

fn ranked_from_task(
    task: &DecisionTask,
    owner: InboxOwnerKey,
    candidate_id: Option<ExceptionCandidateId>,
    detail: Option<&DecisionDetailReference>,
) -> DecisionRankedOwner {
    let task_title = detail
        .map(|detail| detail.task.clone())
        .unwrap_or_else(|| "Recorded task".into());
    let owner_line = detail
        .map(|detail| detail.owner_line.clone())
        .unwrap_or_else(|| "Unknown runtime".into());
    let reason = detail
        .map(|detail| detail.reason.clone())
        .unwrap_or_else(|| "Recorded decision".into());
    let action_label = detail
        .map(|detail| detail.action_label.clone())
        .unwrap_or_else(|| "Open".into());
    let human_time = detail
        .map(|detail| detail.human_time.clone())
        .unwrap_or_else(|| "Time unavailable".into());
    let kind = detail.map(|detail| detail.kind);
    let reasons: Vec<DecisionReason> = task.reasons().cloned().collect();
    DecisionRankedOwner {
        owner,
        priority: task.priority(),
        candidate_id,
        scope: Some(task.primary_reason.scope.clone()),
        reasons,
        coverage_incomplete: task.coverage_incomplete || task.primary_reason.coverage_incomplete,
        reasons_truncated: task.reasons_truncated,
        task: task_title,
        owner_line,
        reason,
        action_label,
        human_time,
        lifecycle: kind.and_then(lifecycle_label),
        verification: kind.and_then(verification_label),
        coverage_note: detail
            .filter(|detail| detail.coverage_partial)
            .map(|_| "Partial coverage".to_owned()),
    }
}

fn lifecycle_label(kind: ExceptionKind) -> Option<String> {
    match kind {
        ExceptionKind::PendingRequest => Some("Waiting for response".into()),
        ExceptionKind::AgentRunning => Some("Working".into()),
        ExceptionKind::AgentCompleted | ExceptionKind::AgentCompletedWithStaleCheck => {
            Some("Completed".into())
        }
        ExceptionKind::AgentFailed => Some("Failed".into()),
        ExceptionKind::AgentInterrupted => Some("Interrupted".into()),
        ExceptionKind::RecordedCheckFailed
        | ExceptionKind::RecordedToolFailed
        | ExceptionKind::IncompleteSummaryCoverage
        | ExceptionKind::IncompleteCaptureCoverage => None,
    }
}

fn verification_label(kind: ExceptionKind) -> Option<String> {
    match kind {
        ExceptionKind::AgentCompleted => Some("Recorded verification".into()),
        ExceptionKind::AgentCompletedWithStaleCheck => {
            Some("Check passed before a later change".into())
        }
        ExceptionKind::RecordedCheckFailed => Some("Recorded check failed".into()),
        _ => None,
    }
}

fn owner_from_scope(scope: &ExceptionScope) -> Option<InboxOwnerKey> {
    let session_id = scope.session_id.clone()?;
    if session_id.is_empty() {
        return None;
    }
    Some(InboxOwnerKey::new(
        scope.source_id.as_str(),
        session_id,
        clean_optional_ref(scope.worker_id.as_deref()),
    ))
}

fn owner_from_decision_task(task: &DecisionTask) -> InboxOwnerKey {
    InboxOwnerKey::new(
        task.owner.source_id.as_str(),
        task.owner.session_id.clone(),
        task.owner.worker_id.as_deref(),
    )
}

fn outcome_scope(scope: &ExceptionScope) -> Option<OutcomeScopeKey> {
    Some(OutcomeScopeKey {
        source_id: scope.source_id.clone(),
        session_id: scope.session_id.clone()?,
        worker_id: clean_optional_ref(scope.worker_id.as_deref()).map(str::to_owned),
        turn_id: clean_optional_ref(scope.turn_id.as_deref()).map(str::to_owned),
    })
}

fn incident_matches_scope(incident: &DecisionIncident, scope: &ExceptionScope) -> bool {
    let Some(session_id) = scope.session_id.as_deref() else {
        return false;
    };
    incident.scope.source_id == scope.source_id
        && incident.scope.session_id == session_id
        && incident.scope.worker_id
            == clean_optional_ref(scope.worker_id.as_deref()).map(str::to_owned)
}

fn queue_id_for_owner(state: &InboxState, owner: &InboxOwnerKey) -> Option<ExceptionCandidateId> {
    let mut fallback = None;
    for item in state.queue().items() {
        let Some(item_owner) = owner_from_scope(&item.scope) else {
            continue;
        };
        if &item_owner != owner {
            continue;
        }
        if item.category != ExceptionCategory::CollectionAttention {
            return Some(item.id.clone());
        }
        if fallback.is_none() {
            fallback = Some(item.id.clone());
        }
    }
    fallback
}

fn clean_optional_ref(value: Option<&str>) -> Option<&str> {
    value.filter(|part| !part.is_empty())
}

fn is_snapshot_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("snapshot") || lower.contains("history changed")
}

fn source_read_failure(source_id: Option<String>, runtime: Option<String>) -> DecisionFailure {
    DecisionFailure {
        kind: DecisionFailureKind::SourceReadFailed,
        source_id,
        runtime,
        message: "Saved history source could not be read.".into(),
    }
}

fn snapshot_drift_failure(
    expected: Option<ReadSnapshot>,
    found: Option<ReadSnapshot>,
    source_id: Option<String>,
) -> DecisionFailure {
    DecisionFailure {
        kind: DecisionFailureKind::SnapshotDrift { expected, found },
        source_id,
        runtime: None,
        message: "History changed while paging; refresh Home.".into(),
    }
}

fn continuation_mismatch(source_id: Option<String>) -> DecisionFailure {
    DecisionFailure {
        kind: DecisionFailureKind::ContinuationMismatch,
        source_id,
        runtime: None,
        message: "History page cursor does not match the selected source.".into(),
    }
}

fn cancelled_failure(source_id: Option<String>) -> DecisionFailure {
    DecisionFailure {
        kind: DecisionFailureKind::Cancelled,
        source_id,
        runtime: None,
        message: "History read cancelled.".into(),
    }
}

fn page_read_failure(
    error: &str,
    source_id: Option<String>,
    expected: Option<ReadSnapshot>,
) -> DecisionFailure {
    if is_snapshot_error(error) {
        snapshot_drift_failure(expected, None, source_id)
    } else {
        source_read_failure(source_id, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::native_review::NativeRequestKind;
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationPage,
        ObservationQuery, ObservationStore,
    };
    use agenturm_store::request_index_page::RequestQuery;
    use agenturm_store::{SessionPage, Store};
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Scratch {
        dir: std::path::PathBuf,
        path: std::path::PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "agenturm-decision-page-{name}-{}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("history.sqlite");
            Self { dir, path }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn lifecycle(
        source: &ExtensionId,
        session: &str,
        worker: Option<&str>,
        turn: &str,
        event: &str,
        state: &str,
        at: u64,
    ) -> Observation {
        let mut identity = ObservationIdentity::session(session);
        identity.worker_id = worker.map(str::to_owned);
        identity.turn_id = Some(turn.into());
        Observation {
            harness_id: source.clone(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind: ObservationKind::Lifecycle {
                state: state.into(),
                reason_code: None,
            },
        }
    }

    fn request_observation(
        source: &ExtensionId,
        session: &str,
        worker: Option<&str>,
        turn: &str,
        event: &str,
        at: u64,
    ) -> Observation {
        let mut identity = ObservationIdentity::session(session);
        identity.worker_id = worker.map(str::to_owned);
        identity.turn_id = Some(turn.into());
        Observation {
            harness_id: source.clone(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind: ObservationKind::NativeRequest(agenturm_kernel::native_review::NativeRequest {
                request_id: "a".repeat(64),
                request_kind: NativeRequestKind::Approval,
                state: agenturm_kernel::native_review::NativeRequestState::Requested,
            }),
        }
    }

    fn check_observation(
        source: &ExtensionId,
        session: &str,
        worker: Option<&str>,
        turn: &str,
        event: &str,
        result: &str,
        at: u64,
    ) -> Observation {
        let mut identity = ObservationIdentity::session(session);
        identity.worker_id = worker.map(str::to_owned);
        identity.turn_id = Some(turn.into());
        Observation {
            harness_id: source.clone(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: result.into(),
            },
        }
    }

    fn commit(path: &std::path::Path, source: &ExtensionId, rows: &[Observation]) {
        static NEXT_COMMIT: AtomicUsize = AtomicUsize::new(0);
        let mut store = Store::open(path).unwrap();
        let expected = ObservationStore::source_cursor(&store, source.as_str()).unwrap();
        let next = format!("loaded-{}", NEXT_COMMIT.fetch_add(1, Ordering::Relaxed) + 1);
        store
            .commit(source.as_str(), expected.as_deref(), &next, rows)
            .unwrap();
    }

    fn owner_keys(page: &DecisionPageModel) -> Vec<InboxOwnerKey> {
        page.ranked.iter().map(|row| row.owner.clone()).collect()
    }

    #[test]
    fn decision_page_empty_inbox_still_shows_active_work() {
        let scratch = Scratch::new("active-work");
        let source = ExtensionId::parse("harness.synthetic-page").unwrap();
        commit(
            &scratch.path,
            &source,
            &[lifecycle(
                &source,
                "session-active",
                Some("worker-active"),
                "turn-active",
                "active-start",
                "running",
                10,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let page = build_saved_page(&store, &scratch.path, &DecisionPageOptions::saved()).unwrap();
        assert_eq!(page.mode(), DecisionPageMode::Saved);
        assert!(page.is_saved());
        assert!(page.source_failures.is_empty());
        assert_eq!(page.sessions_loaded, 1);
        assert_eq!(page.ranked.len(), 1);
        let row = &page.ranked[0];
        assert_eq!(row.priority, DecisionPriority::Working);
        assert_eq!(row.owner.worker_id.as_deref(), Some("worker-active"));
        assert!(
            page.state
                .queue()
                .items()
                .any(|item| item.kind == ExceptionKind::AgentRunning)
        );
        let detail = page
            .detail_for_owner(&row.owner)
            .expect("active worker detail reference");
        assert_eq!(detail.scope.worker_id.as_deref(), Some("worker-active"));
        assert!(detail.verdict.is_some());
        assert!(!detail.owner_line.contains("worker-active"));
    }

    #[test]
    fn decision_page_one_failed_reader_is_isolated_and_disclosed() {
        let scratch = Scratch::new("failed-reader");
        let source_a = ExtensionId::parse("harness.synthetic-page-a").unwrap();
        let source_b = ExtensionId::parse("harness.synthetic-page-b").unwrap();
        commit(
            &scratch.path,
            &source_a,
            &[lifecycle(
                &source_a,
                "session-a",
                None,
                "turn-a",
                "a-running",
                "running",
                20,
            )],
        );
        commit(
            &scratch.path,
            &source_b,
            &[lifecycle(
                &source_b,
                "session-b",
                None,
                "turn-b",
                "b-running",
                "running",
                21,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let failing = FailingReader {
            inner: &store,
            fail_source: source_b.as_str().to_owned(),
        };
        let page =
            build_saved_page(&failing, &scratch.path, &DecisionPageOptions::saved()).unwrap();
        assert_eq!(page.source_failures.len(), 1);
        assert_eq!(
            page.source_failures[0].source_id.as_deref(),
            Some(source_b.as_str())
        );
        assert!(page.is_partial());
        let failed = page
            .source(source_b.as_str())
            .expect("failed source remains visible in coverage");
        assert_eq!(failed.state, DecisionSourceState::ReadFailed);
        assert_eq!(page.failed_sources().count(), 1);
        let loaded = page
            .source(source_a.as_str())
            .expect("healthy source coverage");
        assert_eq!(loaded.state, DecisionSourceState::Loaded);
        assert!(loaded.observations_loaded >= 1);
        assert!(page.state.queue().items().any(
            |item| item.scope.source_id == source_a && item.kind == ExceptionKind::AgentRunning
        ));
        assert!(
            !page.state.queue().items().any(|item| {
                item.scope.source_id == source_b && item.scope.session_id.is_some()
            }),
            "a failed reader must not become a clean session row"
        );
        assert!(page.state.queue().coverage().is_partial());
        assert!(
            page.monitor_health.state
                != agenturm_kernel::decision_priority::MonitorHealthState::Clear
        );
    }

    #[test]
    fn decision_page_new_wait_appears_on_refresh_and_keeps_selected_worker() {
        let scratch = Scratch::new("refresh-wait");
        let source = ExtensionId::parse("harness.synthetic-page-refresh").unwrap();
        commit(
            &scratch.path,
            &source,
            &[lifecycle(
                &source,
                "session-refresh",
                Some("worker-refresh"),
                "turn-refresh",
                "refresh-running",
                "running",
                10,
            )],
        );
        let reader = Store::open_read_only(&scratch.path).unwrap();
        let worker = InboxOwnerKey::new(source.as_str(), "session-refresh", Some("worker-refresh"));
        let options = DecisionPageOptions::saved().with_selected_owner(Some(worker.clone()));
        let first = build_saved_page(&reader, &scratch.path, &options).unwrap();
        assert_eq!(first.selected_owner(), Some(worker.clone()));
        assert!(!first.selected_owner_missing);
        assert!(
            !first
                .state
                .queue()
                .items()
                .any(|item| item.kind == ExceptionKind::PendingRequest)
        );

        commit(
            &scratch.path,
            &source,
            &[request_observation(
                &source,
                "session-refresh",
                Some("worker-refresh"),
                "turn-refresh",
                "refresh-wait",
                20,
            )],
        );
        let second = build_saved_page(&reader, &scratch.path, &options).unwrap();
        assert_ne!(first.snapshot_id, second.snapshot_id);
        assert!(
            second
                .state
                .queue()
                .items()
                .any(|item| item.kind == ExceptionKind::PendingRequest
                    && item.scope.worker_id.as_deref() == Some("worker-refresh"))
        );
        assert_eq!(second.selected_owner(), Some(worker));
        let wait = second
            .ranked
            .iter()
            .find(|row| row.priority == DecisionPriority::ExplicitWait)
            .expect("new wait is ranked");
        assert_eq!(wait.owner.worker_id.as_deref(), Some("worker-refresh"));

        // The opt-in launch path reads the same bounded saved page, so a
        // refresh cannot stay stuck on the launch snapshot.
        let launch = crate::evidence_inbox_page::build_inbox_state(&reader, &scratch.path).unwrap();
        assert!(
            launch
                .queue()
                .items()
                .any(|item| item.kind == ExceptionKind::PendingRequest
                    && item.scope.worker_id.as_deref() == Some("worker-refresh"))
        );
        assert_eq!(
            launch
                .selected_item()
                .map(|item| item.scope.worker_id.as_deref()),
            Some(Some("worker-refresh"))
        );
    }

    #[test]
    fn decision_page_selected_worker_and_ordinary_finished_owner_are_unique() {
        let scratch = Scratch::new("selected-worker");
        let source = ExtensionId::parse("harness.synthetic-page-workers").unwrap();
        commit(
            &scratch.path,
            &source,
            &[
                lifecycle(
                    &source,
                    "session-workers",
                    Some("worker-failed"),
                    "turn-a",
                    "worker-a-running",
                    "running",
                    10,
                ),
                lifecycle(
                    &source,
                    "session-workers",
                    Some("worker-failed"),
                    "turn-a",
                    "worker-a-failed",
                    "failed",
                    11,
                ),
                check_observation(
                    &source,
                    "session-workers",
                    Some("worker-failed"),
                    "turn-a",
                    "worker-a-check-failed",
                    "failed",
                    12,
                ),
                lifecycle(
                    &source,
                    "session-workers",
                    Some("worker-finished"),
                    "turn-b",
                    "worker-b-running",
                    "running",
                    13,
                ),
                lifecycle(
                    &source,
                    "session-workers",
                    Some("worker-finished"),
                    "turn-b",
                    "worker-b-completed",
                    "completed",
                    14,
                ),
                check_observation(
                    &source,
                    "session-workers",
                    Some("worker-finished"),
                    "turn-b",
                    "worker-b-check-passed",
                    "passed",
                    15,
                ),
            ],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let failed_owner =
            InboxOwnerKey::new(source.as_str(), "session-workers", Some("worker-failed"));
        let finished_owner =
            InboxOwnerKey::new(source.as_str(), "session-workers", Some("worker-finished"));
        let options = DecisionPageOptions::saved().with_selected_owner(Some(failed_owner.clone()));
        let mut page = build_saved_page(&store, &scratch.path, &options).unwrap();
        let owners = owner_keys(&page);
        let unique: BTreeSet<_> = owners.iter().cloned().collect();
        assert_eq!(owners.len(), unique.len(), "no duplicate owners");
        assert!(owners.contains(&failed_owner));
        assert!(
            owners.contains(&finished_owner),
            "an ordinary finished worker with zero exceptions must still appear"
        );
        assert_eq!(page.selected_owner(), Some(failed_owner.clone()));
        let selected = page
            .selected_detail_reference()
            .expect("selected worker detail reference");
        assert_eq!(selected.scope.worker_id.as_deref(), Some("worker-failed"));
        assert_eq!(selected.owner.as_ref(), Some(&failed_owner));
        assert!(!selected.owner_line.contains("worker-failed"));
        assert!(
            selected
                .incidents
                .iter()
                .any(|incident| { incident.scope.worker_id.as_deref() == Some("worker-failed") })
        );
        let finished = page
            .ranked
            .iter()
            .find(|row| row.owner == finished_owner)
            .expect("finished worker ranked");
        assert_eq!(finished.priority, DecisionPriority::RecentFinished);
        assert_eq!(
            page.state
                .queue()
                .items()
                .filter(|item| {
                    item.category != ExceptionCategory::CollectionAttention
                        && owner_from_scope(&item.scope) == Some(finished_owner.clone())
                })
                .count(),
            1,
            "each exact owner appears only once in the run queue"
        );
        assert!(page.detail_for_scope(&selected.scope).is_some());
        assert!(page.select_owner(&finished_owner));
        assert_eq!(page.selected_owner(), Some(finished_owner.clone()));
        assert_eq!(
            page.selected_detail_reference().unwrap().owner.as_ref(),
            Some(&finished_owner)
        );
        let missing = InboxOwnerKey::new(source.as_str(), "session-workers", Some("worker-ghost"));
        assert!(!page.select_owner(&missing));
    }

    #[test]
    fn decision_page_finished_session_without_exceptions_is_included() {
        let scratch = Scratch::new("finished-clean");
        let source = ExtensionId::parse("harness.synthetic-page-finished").unwrap();
        commit(
            &scratch.path,
            &source,
            &[
                lifecycle(
                    &source,
                    "session-finished",
                    None,
                    "turn-finished",
                    "finished-running",
                    "running",
                    10,
                ),
                lifecycle(
                    &source,
                    "session-finished",
                    None,
                    "turn-finished",
                    "finished-completed",
                    "completed",
                    11,
                ),
                check_observation(
                    &source,
                    "session-finished",
                    None,
                    "turn-finished",
                    "finished-check-passed",
                    "passed",
                    12,
                ),
            ],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let page = build_saved_page(&store, &scratch.path, &DecisionPageOptions::saved()).unwrap();
        let owner = InboxOwnerKey::new(source.as_str(), "session-finished", None);
        let row = page
            .ranked
            .iter()
            .find(|row| row.owner == owner)
            .expect("clean finished session is still ranked");
        assert_eq!(row.priority, DecisionPriority::RecentFinished);
        assert!(
            page.state
                .queue()
                .items()
                .any(|item| item.kind == ExceptionKind::AgentCompleted
                    && item.scope.session_id.as_deref() == Some("session-finished"))
        );
    }

    #[test]
    fn decision_page_continuation_reaches_25th_session_without_silent_truncation() {
        let scratch = Scratch::new("continuation");
        let source = ExtensionId::parse("harness.synthetic-page-25").unwrap();
        let rows: Vec<_> = (1..=25)
            .map(|index| {
                lifecycle(
                    &source,
                    &format!("session-{index:02}"),
                    None,
                    &format!("turn-{index:02}"),
                    &format!("event-{index:02}"),
                    "running",
                    100 - index as u64,
                )
            })
            .collect();
        commit(&scratch.path, &source, &rows);
        let store = Store::open_read_only(&scratch.path).unwrap();
        let options = DecisionPageOptions::saved();
        let first = build_saved_page(&store, &scratch.path, &options).unwrap();
        assert_eq!(first.sessions_loaded, 24);
        assert_eq!(first.sessions_limit, 24);
        assert!(first.sessions_truncated);
        assert!(first.has_more_sessions());
        let cursor = first.next_sessions.clone().expect("25th session cursor");
        assert_eq!(cursor.snapshot_id(), first.snapshot_id);
        let second_options = options
            .clone()
            .with_page(DecisionPageRequest::AfterSessions(cursor));
        let second = build_saved_page(&store, &scratch.path, &second_options).unwrap();
        assert_eq!(second.snapshot_id, first.snapshot_id);
        assert_eq!(second.sessions_loaded, 1);
        assert!(!second.has_more_sessions());
        assert!(
            second
                .ranked
                .iter()
                .any(|row| row.owner.session_id == "session-25")
        );
    }

    #[test]
    fn decision_page_discloses_501st_observation_without_silent_truncation() {
        let scratch = Scratch::new("obs-501");
        let source = ExtensionId::parse("harness.synthetic-page-501").unwrap();
        let mut rows: Vec<_> = (1..=500)
            .map(|index| {
                let mut row = lifecycle(
                    &source,
                    "session-501",
                    None,
                    "turn-501",
                    &format!("activity-{index:03}"),
                    "running",
                    index,
                );
                row.kind = ObservationKind::Activity {
                    category: "synthetic".into(),
                };
                row
            })
            .collect();
        rows.push(lifecycle(
            &source,
            "session-501",
            None,
            "turn-501",
            "running-final",
            "running",
            501,
        ));
        commit(&scratch.path, &source, &rows);
        let store = Store::open_read_only(&scratch.path).unwrap();
        let page = build_saved_page(&store, &scratch.path, &DecisionPageOptions::saved()).unwrap();
        let owner = InboxOwnerKey::new(source.as_str(), "session-501", None);
        let window = page
            .observation_window(&owner)
            .expect("session observation window");
        assert_eq!(window.limit, 500);
        assert_eq!(window.loaded, 500);
        assert!(window.has_more);
        assert!(page.observations_truncated);
        assert!(page.has_more_observations());
        assert!(page.is_partial());
        let next = window.next.as_ref().expect("older observation cursor");
        assert_eq!(next.owner, owner);
        assert_eq!(next.snapshot_id, page.snapshot_id);
        assert_eq!(page.mode_label(), "Saved history");
    }

    #[test]
    fn decision_page_empty_selected_source_is_explicit_not_all_clear() {
        let scratch = Scratch::new("empty-source");
        let source = ExtensionId::parse("harness.synthetic-page-empty").unwrap();
        commit(&scratch.path, &source, &[]);
        let store = Store::open_read_only(&scratch.path).unwrap();
        let options = DecisionPageOptions::saved()
            .with_source(DecisionSourceScope::One(source.as_str().to_owned()));
        let page = build_saved_page(&store, &scratch.path, &options).unwrap();
        assert!(page.ranked.is_empty());
        let coverage = page
            .source(source.as_str())
            .expect("empty source coverage is explicit");
        assert!(coverage.is_empty());
        assert_eq!(coverage.safe_label(), "Unknown runtime");
        assert!(
            page.state
                .queue()
                .items()
                .any(|item| item.kind == ExceptionKind::IncompleteCaptureCoverage)
        );
        assert!(!page.monitor_health.is_clear());
    }

    /// Test reader that fails one source's observation reads while delegating
    /// every other path to the real read-only store.
    struct FailingReader<'a> {
        inner: &'a Store,
        fail_source: String,
    }

    impl ObservationStore for FailingReader<'_> {
        fn source_cursor(&self, source_id: &str) -> Result<Option<String>, String> {
            ObservationStore::source_cursor(self.inner, source_id)
        }

        fn load_observations(&self, limit: usize) -> Result<ObservationPage, String> {
            ObservationStore::load_observations(self.inner, limit)
        }

        fn commit(
            &mut self,
            _source_id: &str,
            _expected_cursor: Option<&str>,
            _next_cursor: &str,
            _rows: &[Observation],
        ) -> Result<agenturm_kernel::StoreCommit, String> {
            Err("test reader is read-only".into())
        }

        fn query_observations(&self, query: &ObservationQuery) -> Result<ObservationPage, String> {
            if query.harness_id.as_deref() == Some(self.fail_source.as_str()) {
                return Err("private injected reader failure".into());
            }
            ObservationStore::query_observations(self.inner, query)
        }
    }

    impl HistoryReader for FailingReader<'_> {
        fn query_review_history(
            &self,
            query: &ObservationQuery,
            turn: Option<&str>,
            worker: Option<Option<&str>>,
        ) -> Result<Option<ObservationPage>, String> {
            if query.harness_id.as_deref() == Some(self.fail_source.as_str()) {
                return Err("private injected reader failure".into());
            }
            HistoryReader::query_review_history(self.inner, query, turn, worker)
        }

        fn query_pending_requests(
            &self,
            query: &RequestQuery,
        ) -> Result<Option<agenturm_store::request_index_page::RequestPage>, String> {
            HistoryReader::query_pending_requests(self.inner, query)
        }

        fn review_ledger(
            &self,
            path: &std::path::Path,
            session: &RecordedSession,
        ) -> Result<crate::ReviewLedger, String> {
            HistoryReader::review_ledger(self.inner, path, session)
        }

        fn query_selected_evals(
            &self,
            source: &ExtensionId,
            query: &agenturm_store::SelectedEvalQuery,
        ) -> Result<Option<agenturm_store::SelectedEvalPage>, String> {
            HistoryReader::query_selected_evals(self.inner, source, query)
        }

        fn workspace_history_identity(&self) -> Option<String> {
            HistoryReader::workspace_history_identity(self.inner)
        }

        fn session_title_store(&self) -> Option<&Store> {
            HistoryReader::session_title_store(self.inner)
        }

        fn workspace_ledger(
            &self,
            marker: &std::path::Path,
        ) -> Result<agenturm_store::WorkspaceLedger, String> {
            HistoryReader::workspace_ledger(self.inner, marker)
        }

        fn query_execution_clocks(
            &self,
            query: &agenturm_store::native_attention::ExecutionClockQuery,
        ) -> Result<agenturm_store::native_attention::ExecutionClockPage, String> {
            HistoryReader::query_execution_clocks(self.inner, query)
        }

        fn query_native_attention(
            &self,
            query: &agenturm_store::native_attention::NativeAttentionQuery,
        ) -> Result<agenturm_store::native_attention::NativeAttentionPage, String> {
            HistoryReader::query_native_attention(self.inner, query)
        }

        fn query_standalone_trace(
            &self,
            query: &agenturm_store::StandaloneTraceQuery,
        ) -> Result<ObservationPage, String> {
            HistoryReader::query_standalone_trace(self.inner, query)
        }

        fn query_projected_history(
            &self,
            query: &ObservationQuery,
            projection: &agenturm_kernel::retained_history::HistoryProjection,
            turn: Option<&str>,
            worker: Option<Option<&str>>,
        ) -> Result<ObservationPage, String> {
            HistoryReader::query_projected_history(self.inner, query, projection, turn, worker)
        }

        fn query_mcp_traces(
            &self,
            query: &agenturm_store::McpTraceQuery,
        ) -> Result<Option<ObservationPage>, String> {
            HistoryReader::query_mcp_traces(self.inner, query)
        }

        fn query_metric_history(
            &self,
            query: &agenturm_kernel::retained_history::MetricHistoryQuery,
        ) -> Result<agenturm_kernel::retained_history::MetricHistoryPage, String> {
            HistoryReader::query_metric_history(self.inner, query)
        }

        fn query_usage_history(
            &self,
            query: &agenturm_kernel::retained_history::UsageHistoryQuery,
        ) -> Result<agenturm_kernel::retained_history::UsageHistoryPage, String> {
            HistoryReader::query_usage_history(self.inner, query)
        }

        fn query_sessions(&self, query: &SessionQuery) -> Result<SessionPage, String> {
            HistoryReader::query_roster_sessions(self.inner, query)
        }

        fn query_roster_sessions(&self, query: &SessionQuery) -> Result<SessionPage, String> {
            HistoryReader::query_roster_sessions(self.inner, query)
        }

        fn query_linked_traces(&self, query: &ObservationQuery) -> Result<ObservationPage, String> {
            HistoryReader::query_linked_traces(self.inner, query)
        }

        fn query_linked_turn_traces(
            &self,
            query: &ObservationQuery,
            turn_id: &str,
            worker_id: Option<&str>,
        ) -> Result<ObservationPage, String> {
            HistoryReader::query_linked_turn_traces(self.inner, query, turn_id, worker_id)
        }

        fn review_trace_turn(
            &self,
            query: &crate::TraceReviewQuery,
        ) -> Result<Option<crate::ResolvedTraceReview>, String> {
            HistoryReader::review_trace_turn(self.inner, query)
        }
    }

    #[test]
    fn decision_page_mode_is_explicit_for_live_and_saved() {
        let scratch = Scratch::new("modes");
        let source = ExtensionId::parse("harness.synthetic-page-mode").unwrap();
        commit(
            &scratch.path,
            &source,
            &[lifecycle(
                &source,
                "session-mode",
                None,
                "turn-mode",
                "mode-running",
                "running",
                10,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let saved = build_saved_page(&store, &scratch.path, &DecisionPageOptions::live()).unwrap();
        assert_eq!(saved.mode(), DecisionPageMode::Saved);
        assert!(saved.is_saved());
        let live = build_live_page(&store, &scratch.path, &DecisionPageOptions::saved()).unwrap();
        assert_eq!(live.mode(), DecisionPageMode::Live);
        assert!(live.is_live());
        assert_eq!(live.mode_label(), "Live");
    }

    #[test]
    fn decision_page_batched_window_preserves_revisions_and_source_isolation() {
        let scratch = Scratch::new("revision-isolation");
        let source_a = ExtensionId::parse("harness.synthetic-rev-a").unwrap();
        let source_b = ExtensionId::parse("harness.synthetic-rev-b").unwrap();
        commit(
            &scratch.path,
            &source_a,
            &[lifecycle(
                &source_a,
                "shared-session",
                None,
                "turn-a",
                "shared-event",
                "running",
                10,
            )],
        );
        let mut corrected = lifecycle(
            &source_a,
            "shared-session",
            None,
            "turn-a",
            "shared-event",
            "failed",
            30,
        );
        corrected.revision = 1;
        commit(&scratch.path, &source_a, &[corrected]);
        commit(
            &scratch.path,
            &source_b,
            &[lifecycle(
                &source_b,
                "shared-session",
                None,
                "turn-b",
                "other-event",
                "running",
                20,
            )],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let page = build_saved_page(&store, &scratch.path, &DecisionPageOptions::saved()).unwrap();
        assert!(!page.evidence_pending);
        let owner_a = InboxOwnerKey::new(source_a.as_str(), "shared-session", None);
        let owner_b = InboxOwnerKey::new(source_b.as_str(), "shared-session", None);
        assert!(page.owners.contains_key(&owner_a));
        assert!(page.owners.contains_key(&owner_b));
        let row_a = page
            .ranked
            .iter()
            .find(|row| row.owner == owner_a)
            .expect("source A owner ranked");
        assert!(
            !row_a.reasons.iter().any(|reason| {
                matches!(
                    reason.kind,
                    agenturm_kernel::decision_priority::DecisionReasonKind::Exception(
                        ExceptionKind::AgentRunning
                    )
                )
            }),
            "superseded revision 0 must not remain active"
        );
        let row_b = page
            .ranked
            .iter()
            .find(|row| row.owner == owner_b)
            .expect("source B owner ranked");
        assert_eq!(row_b.priority, DecisionPriority::Working);
        let detail_a = page.detail_for_owner(&owner_a).expect("source A detail");
        assert_eq!(detail_a.scope.source_id, source_a);
        assert_eq!(detail_a.kind, ExceptionKind::AgentFailed);
        let detail_b = page.detail_for_owner(&owner_b).expect("source B detail");
        assert_eq!(detail_b.scope.source_id, source_b);
        assert_eq!(detail_b.kind, ExceptionKind::AgentRunning);

        let one = build_saved_page(
            &store,
            &scratch.path,
            &DecisionPageOptions::saved()
                .with_source(DecisionSourceScope::One(source_a.as_str().to_owned())),
        )
        .unwrap();
        assert!(one.ranked.iter().all(|row| row.owner == owner_a));
        assert!(!one.owners.contains_key(&owner_b));
    }

    /// Reader wrapper that fails closed on any observation-history read while
    /// delegating the bounded roster/request/ledger contracts. Used to prove
    /// the summary page never falls back to the 500-observation fan-out.
    struct SummaryOnlyReader<'a> {
        inner: &'a Store,
    }

    impl ObservationStore for SummaryOnlyReader<'_> {
        fn source_cursor(&self, source_id: &str) -> Result<Option<String>, String> {
            ObservationStore::source_cursor(self.inner, source_id)
        }

        fn load_observations(&self, limit: usize) -> Result<ObservationPage, String> {
            ObservationStore::load_observations(self.inner, limit)
        }

        fn commit(
            &mut self,
            _source_id: &str,
            _expected_cursor: Option<&str>,
            _next_cursor: &str,
            _rows: &[Observation],
        ) -> Result<agenturm_kernel::StoreCommit, String> {
            Err("test reader is read-only".into())
        }

        fn query_observations(&self, _query: &ObservationQuery) -> Result<ObservationPage, String> {
            Err("observation read is forbidden on the summary path".into())
        }
    }

    impl HistoryReader for SummaryOnlyReader<'_> {
        fn query_review_history(
            &self,
            _query: &ObservationQuery,
            _turn: Option<&str>,
            _worker: Option<Option<&str>>,
        ) -> Result<Option<ObservationPage>, String> {
            Err("observation read is forbidden on the summary path".into())
        }

        fn query_pending_requests(
            &self,
            query: &RequestQuery,
        ) -> Result<Option<agenturm_store::request_index_page::RequestPage>, String> {
            HistoryReader::query_pending_requests(self.inner, query)
        }

        fn review_ledger(
            &self,
            path: &std::path::Path,
            session: &RecordedSession,
        ) -> Result<crate::ReviewLedger, String> {
            HistoryReader::review_ledger(self.inner, path, session)
        }

        fn query_selected_evals(
            &self,
            source: &ExtensionId,
            query: &agenturm_store::SelectedEvalQuery,
        ) -> Result<Option<agenturm_store::SelectedEvalPage>, String> {
            HistoryReader::query_selected_evals(self.inner, source, query)
        }

        fn workspace_history_identity(&self) -> Option<String> {
            HistoryReader::workspace_history_identity(self.inner)
        }

        fn session_title_store(&self) -> Option<&Store> {
            HistoryReader::session_title_store(self.inner)
        }

        fn workspace_ledger(
            &self,
            marker: &std::path::Path,
        ) -> Result<agenturm_store::WorkspaceLedger, String> {
            HistoryReader::workspace_ledger(self.inner, marker)
        }

        fn query_execution_clocks(
            &self,
            query: &agenturm_store::native_attention::ExecutionClockQuery,
        ) -> Result<agenturm_store::native_attention::ExecutionClockPage, String> {
            HistoryReader::query_execution_clocks(self.inner, query)
        }

        fn query_native_attention(
            &self,
            query: &agenturm_store::native_attention::NativeAttentionQuery,
        ) -> Result<agenturm_store::native_attention::NativeAttentionPage, String> {
            HistoryReader::query_native_attention(self.inner, query)
        }

        fn query_standalone_trace(
            &self,
            _query: &agenturm_store::StandaloneTraceQuery,
        ) -> Result<ObservationPage, String> {
            Err("observation read is forbidden on the summary path".into())
        }

        fn query_projected_history(
            &self,
            _query: &ObservationQuery,
            _projection: &agenturm_kernel::retained_history::HistoryProjection,
            _turn: Option<&str>,
            _worker: Option<Option<&str>>,
        ) -> Result<ObservationPage, String> {
            Err("observation read is forbidden on the summary path".into())
        }

        fn query_mcp_traces(
            &self,
            _query: &agenturm_store::McpTraceQuery,
        ) -> Result<Option<ObservationPage>, String> {
            Err("observation read is forbidden on the summary path".into())
        }

        fn query_metric_history(
            &self,
            query: &agenturm_kernel::retained_history::MetricHistoryQuery,
        ) -> Result<agenturm_kernel::retained_history::MetricHistoryPage, String> {
            HistoryReader::query_metric_history(self.inner, query)
        }

        fn query_usage_history(
            &self,
            query: &agenturm_kernel::retained_history::UsageHistoryQuery,
        ) -> Result<agenturm_kernel::retained_history::UsageHistoryPage, String> {
            HistoryReader::query_usage_history(self.inner, query)
        }

        fn query_sessions(&self, query: &SessionQuery) -> Result<SessionPage, String> {
            HistoryReader::query_roster_sessions(self.inner, query)
        }

        fn query_roster_sessions(&self, query: &SessionQuery) -> Result<SessionPage, String> {
            HistoryReader::query_roster_sessions(self.inner, query)
        }

        fn query_linked_traces(
            &self,
            _query: &ObservationQuery,
        ) -> Result<ObservationPage, String> {
            Err("observation read is forbidden on the summary path".into())
        }

        fn query_linked_turn_traces(
            &self,
            _query: &ObservationQuery,
            _turn_id: &str,
            _worker_id: Option<&str>,
        ) -> Result<ObservationPage, String> {
            Err("observation read is forbidden on the summary path".into())
        }

        fn review_trace_turn(
            &self,
            query: &crate::TraceReviewQuery,
        ) -> Result<Option<crate::ResolvedTraceReview>, String> {
            HistoryReader::review_trace_turn(self.inner, query)
        }
    }

    #[test]
    fn decision_summary_page_uses_indexed_rows_and_pending_evidence_without_observations() {
        let scratch = Scratch::new("summary-indexed");
        let source = ExtensionId::parse("harness.synthetic-summary").unwrap();
        commit(
            &scratch.path,
            &source,
            &[
                lifecycle(
                    &source,
                    "session-summary",
                    Some("worker-summary"),
                    "turn-summary",
                    "summary-running",
                    "running",
                    10,
                ),
                request_observation(
                    &source,
                    "session-summary",
                    Some("worker-summary"),
                    "turn-summary",
                    "summary-wait",
                    20,
                ),
            ],
        );
        let anchor = agenturm_store::WorkspaceAnchor {
            harness_id: source.clone(),
            session_id: "session-summary".into(),
            worker_id: None,
            turn_id: None,
        };
        agenturm_store::WorkspaceLedger::open(&scratch.path)
            .unwrap()
            .create_task(Some(&anchor), "Review the indexed summary task", "")
            .unwrap();
        let store = Store::open_read_only(&scratch.path).unwrap();
        let reader = SummaryOnlyReader { inner: &store };
        let worker = InboxOwnerKey::new(source.as_str(), "session-summary", Some("worker-summary"));
        let options = DecisionPageOptions::saved().with_selected_owner(Some(worker.clone()));
        let page =
            load_decision_summary_page(&reader, &scratch.path, &options, &AtomicBool::new(false))
                .unwrap();
        assert!(page.evidence_pending);
        assert!(decision_page_truncated(&page));
        assert!(page.is_partial());
        assert!(page.observation_windows.is_empty());
        assert_eq!(page.sessions_loaded, 1);
        assert_eq!(page.selected_owner(), Some(worker.clone()));
        assert!(!page.selected_owner_missing);
        let owner = page.owners.get(&worker).expect("real worker owner label");
        assert_eq!(
            owner.task.as_deref(),
            Some("Review the indexed summary task")
        );
        assert!(page.candidates.iter().any(|candidate| {
            candidate.kind == ExceptionKind::AgentRunning
                && candidate.scope.worker_id.as_deref() == Some("worker-summary")
        }));
        assert!(
            page.state
                .queue()
                .items()
                .any(|item| item.kind == ExceptionKind::PendingRequest
                    && item.scope.worker_id.as_deref() == Some("worker-summary"))
        );
        let ranked = page
            .ranked
            .iter()
            .find(|row| row.owner == worker)
            .expect("worker summary ranked");
        assert_eq!(ranked.priority, DecisionPriority::ExplicitWait);
        assert!(ranked.reasons.len() >= 2);
        assert!(
            page.verdicts
                .verdicts
                .iter()
                .all(|verdict| verdict.verification.checks.is_empty())
        );
        assert!(page.incidents.incidents.is_empty());
        let input = decision_home_input(&page);
        assert!(input.history_truncated);
        assert!(
            decision_home_notice(&page)
                .unwrap_or_default()
                .to_ascii_lowercase()
                .contains("pending")
        );
        let reviews = decision_reviews(&page);
        assert!(!reviews.is_empty());
        for review in reviews.values() {
            assert_eq!(review.status, DecisionAnswerStatus::Unverified);
            assert!(review.checks.is_empty());
            assert!(review.incidents.is_empty());
            assert!(review.coverage_partial);
            assert_eq!(
                review.coverage_note.as_deref(),
                Some("pending evidence check")
            );
            assert!(!review.limitations.is_empty());
        }
        assert!(!page.monitor_health.is_clear());
        assert!(page.health.model().coverage_limited());
    }

    #[test]
    fn decision_summary_page_never_invents_check_success() {
        let scratch = Scratch::new("summary-no-success");
        let source = ExtensionId::parse("harness.synthetic-summary-pass").unwrap();
        commit(
            &scratch.path,
            &source,
            &[
                lifecycle(
                    &source,
                    "session-pass",
                    None,
                    "turn-pass",
                    "pass-running",
                    "running",
                    10,
                ),
                lifecycle(
                    &source,
                    "session-pass",
                    None,
                    "turn-pass",
                    "pass-completed",
                    "completed",
                    11,
                ),
                check_observation(
                    &source,
                    "session-pass",
                    None,
                    "turn-pass",
                    "pass-check",
                    "passed",
                    12,
                ),
            ],
        );
        let store = Store::open_read_only(&scratch.path).unwrap();
        let page = load_decision_summary_page(
            &store,
            &scratch.path,
            &DecisionPageOptions::saved(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(page.evidence_pending);
        let completed = page
            .candidates
            .iter()
            .find(|candidate| candidate.kind == ExceptionKind::AgentCompleted)
            .expect("recorded lifecycle completion remains visible");
        match &completed.detail {
            agenturm_kernel::exception_candidates::ExceptionDetail::Completed {
                verification,
                ..
            } => assert_ne!(
                *verification,
                agenturm_kernel::work_summary::VerificationStatus::Passed
            ),
            other => panic!("unexpected completed detail: {other:?}"),
        }
        assert!(
            page.verdicts
                .verdicts
                .iter()
                .all(|verdict| verdict.verification.checks.is_empty())
        );
        assert!(page.incidents.incidents.is_empty());
        assert!(!page.monitor_health.is_clear());
        assert!(page.health.model().coverage_limited());
        let review = page
            .state
            .queue()
            .items()
            .find(|item| item.kind == ExceptionKind::AgentCompleted)
            .and_then(|item| decision_reviews(&page).remove(&item.id))
            .expect("completed review exists");
        assert_eq!(review.status, DecisionAnswerStatus::Unverified);
        assert!(review.checks.is_empty());
    }

    #[test]
    fn decision_summary_page_continuation_reaches_25th_session_without_observations() {
        let scratch = Scratch::new("summary-continuation");
        let source = ExtensionId::parse("harness.synthetic-summary-25").unwrap();
        let rows: Vec<_> = (1..=25)
            .map(|index| {
                lifecycle(
                    &source,
                    &format!("session-{index:02}"),
                    None,
                    &format!("turn-{index:02}"),
                    &format!("event-{index:02}"),
                    "running",
                    100 - index as u64,
                )
            })
            .collect();
        commit(&scratch.path, &source, &rows);
        let store = Store::open_read_only(&scratch.path).unwrap();
        let reader = SummaryOnlyReader { inner: &store };
        let options = DecisionPageOptions::saved();
        let first =
            load_decision_summary_page(&reader, &scratch.path, &options, &AtomicBool::new(false))
                .unwrap();
        assert!(first.evidence_pending);
        assert_eq!(first.sessions_loaded, 24);
        assert!(first.sessions_truncated);
        assert!(first.has_more_sessions());
        let cursor = first.next_sessions.clone().expect("25th session cursor");
        let second = load_decision_summary_page(
            &reader,
            &scratch.path,
            &options.with_page(DecisionPageRequest::AfterSessions(cursor)),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(second.snapshot_id, first.snapshot_id);
        assert_eq!(second.sessions_loaded, 1);
        assert!(!second.has_more_sessions());
        assert!(
            second
                .ranked
                .iter()
                .any(|row| row.owner.session_id == "session-25")
        );
        assert!(second.evidence_pending);
    }

    #[test]
    fn decision_summary_page_respects_cancel_and_empty_source() {
        let scratch = Scratch::new("summary-cancel-empty");
        let source = ExtensionId::parse("harness.synthetic-summary-empty").unwrap();
        commit(&scratch.path, &source, &[]);
        let store = Store::open_read_only(&scratch.path).unwrap();
        let cancel = AtomicBool::new(true);
        let failure = load_decision_summary_page(
            &store,
            &scratch.path,
            &DecisionPageOptions::saved(),
            &cancel,
        )
        .expect_err("cancelled summary fails closed");
        assert_eq!(failure.kind, DecisionFailureKind::Cancelled);

        let page = load_decision_summary_page(
            &store,
            &scratch.path,
            &DecisionPageOptions::saved()
                .with_source(DecisionSourceScope::One(source.as_str().to_owned())),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(page.evidence_pending);
        assert!(page.ranked.is_empty());
        assert!(
            page.source(source.as_str())
                .is_some_and(|coverage| coverage.is_empty())
        );
        assert!(!page.monitor_health.is_clear());
        assert!(page.health.model().coverage_limited());
    }

    #[test]
    fn decision_page_cancelled_read_does_not_touch_store() {
        let scratch = Scratch::new("cancel");
        let source = ExtensionId::parse("harness.synthetic-page-cancel").unwrap();
        commit(&scratch.path, &source, &[]);
        let store = Store::open_read_only(&scratch.path).unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let outcome = load_decision_page(
            &store,
            &scratch.path,
            &DecisionPageOptions::saved(),
            &cancel,
        );
        let failure = outcome.expect_err("cancelled read fails closed");
        assert_eq!(failure.kind, DecisionFailureKind::Cancelled);
    }
}
