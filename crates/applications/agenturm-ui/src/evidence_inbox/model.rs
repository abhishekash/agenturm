//! Pure presenter projection from ER-02 exception candidates to ordinary-view
//! inbox items. It resolves safe labels, evidence-backed reasons, the latest
//! relevant fact, one next action, distinct capture states and technical
//! references. No provider-name branching and no raw payload text live here.

use std::collections::BTreeMap;

use agenturm_kernel::MetricRow;
use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::evidence_contracts::{
    CaptureClass, CaptureClassCoverage, CaptureReason, CaptureState, EvidenceReference,
    EvidenceReferenceKind, EvidenceReferenceRole,
};
use agenturm_kernel::exception_candidates::{
    ExceptionCandidate, ExceptionCandidateCoverage, ExceptionCandidateId, ExceptionCategory,
    ExceptionDetail, ExceptionIdentityAnchor, ExceptionKind, ExceptionReduction, ExceptionScope,
    ExceptionSelectionCoverage, MAX_EXCEPTION_CANDIDATES,
};
use agenturm_kernel::native_review::NativeRequestKind;
use agenturm_kernel::work_summary::{
    CoverageReason, CoverageState, FactRef, OutcomeState, PendingRequestReason, SummaryValue,
    VerificationStatus, WorkActionKind,
};
use time::OffsetDateTime;

/// Fixed-width UTC human clock used in ordinary rows (`YYYY-MM-DD HH:MM:SS`).
/// Zero or unusable timestamps stay explicitly unavailable instead of being
/// replaced by wall-clock time.
pub fn human_time(unix_ns: Option<u64>) -> String {
    match unix_ns.filter(|value| *value != 0) {
        Some(value) => OffsetDateTime::from_unix_timestamp_nanos(i128::from(value))
            .map(|instant| {
                format!(
                    "{} {:02}:{:02}:{:02}",
                    instant.date(),
                    instant.hour(),
                    instant.minute(),
                    instant.second()
                )
            })
            .unwrap_or_else(|_| "Time unavailable".into()),
        None => "Time unavailable".into(),
    }
}

/// Exact owner key (source, session, optional worker). Turn IDs never select a
/// different owner label.
#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct InboxOwnerKey {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
}

impl InboxOwnerKey {
    pub fn new(
        source_id: impl Into<String>,
        session_id: impl Into<String>,
        worker_id: Option<&str>,
    ) -> Self {
        Self {
            source_id: source_id.into(),
            session_id: session_id.into(),
            worker_id: worker_id.map(str::to_owned),
        }
    }

    fn from_scope(scope: &ExceptionScope) -> Option<Self> {
        Some(Self {
            source_id: scope.source_id.as_str().to_owned(),
            session_id: scope.session_id.clone()?,
            worker_id: scope.worker_id.clone(),
        })
    }

    fn session_only(scope: &ExceptionScope) -> Option<Self> {
        Some(Self {
            source_id: scope.source_id.as_str().to_owned(),
            session_id: scope.session_id.clone()?,
            worker_id: None,
        })
    }
}

/// Caller-supplied safe human labels for one exact owner scope. Labels must be
/// display metadata (task title, project label, runtime label, optional worker
/// display name); raw paths, prompts and payloads do not belong here.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InboxOwner {
    pub task: Option<String>,
    pub project: Option<String>,
    pub runtime: String,
    pub worker_name: Option<String>,
}

impl InboxOwner {
    pub fn new(
        task: impl Into<String>,
        project: Option<&str>,
        runtime: impl Into<String>,
        worker_name: Option<&str>,
    ) -> Self {
        Self {
            task: Some(task.into()),
            project: project.map(str::to_owned),
            runtime: runtime.into(),
            worker_name: worker_name.map(str::to_owned),
        }
    }
}

const RUN_FALLBACK: &str = "Recorded run";

/// Stable non-Untitled task label derived from safe project/runtime labels
/// when no admitted title was supplied.
fn derived_task_label(project: Option<&str>, runtime: &str) -> String {
    let usable = |value: &str| {
        let trimmed = value.trim();
        !trimmed.is_empty()
            && !trimmed.contains(['/', '\\'])
            && !trimmed.chars().any(char::is_control)
            && !trimmed.eq_ignore_ascii_case("Unknown runtime")
            && !trimmed.eq_ignore_ascii_case("Untitled task")
            && !trimmed.eq_ignore_ascii_case("Unnamed task")
    };
    if let Some(project) = project.filter(|value| usable(value)) {
        return format!("{} run", project.trim());
    }
    if usable(runtime) {
        return format!("{} run", runtime.trim());
    }
    RUN_FALLBACK.to_owned()
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ResolvedOwner {
    task: String,
    project: Option<String>,
    runtime: String,
    worker_name: Option<String>,
    worker_scope: bool,
}

impl ResolvedOwner {
    fn owner_line(&self) -> String {
        let mut parts = Vec::new();
        if let Some(project) = self
            .project
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            parts.push(project.to_owned());
        }
        let runtime = self.runtime.trim();
        if !runtime.is_empty() {
            parts.push(runtime.to_owned());
        }
        if let Some(worker) = self
            .worker_name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            parts.push(worker.to_owned());
        } else if self.worker_scope {
            parts.push("Worker".into());
        }
        if parts.is_empty() {
            "Unknown runtime".into()
        } else {
            parts.join(" · ")
        }
    }
}

/// Safe display-label lookup keyed by exact owner identity. A new provider
/// works through this contract without any provider-name branch.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InboxCatalog {
    owners: BTreeMap<InboxOwnerKey, InboxOwner>,
    sources: BTreeMap<String, String>,
}

impl InboxCatalog {
    pub fn insert_owner(
        &mut self,
        source_id: impl Into<String>,
        session_id: impl Into<String>,
        worker_id: Option<&str>,
        owner: InboxOwner,
    ) {
        self.owners
            .insert(InboxOwnerKey::new(source_id, session_id, worker_id), owner);
    }

    /// Runtime label for a source without a session row. Never pass the raw
    /// source identifier as the label.
    pub fn insert_source(&mut self, source_id: impl Into<String>, runtime: impl Into<String>) {
        self.sources.insert(source_id.into(), runtime.into());
    }

    fn resolve(&self, scope: &ExceptionScope) -> ResolvedOwner {
        let source_runtime = self
            .sources
            .get(scope.source_id.as_str())
            .cloned()
            .unwrap_or_else(|| "Unknown runtime".into());
        let worker_scope = scope.worker_id.is_some();
        let exact = InboxOwnerKey::from_scope(scope).and_then(|key| self.owners.get(&key).cloned());
        let owner = exact.or_else(|| {
            if worker_scope {
                // A worker may inherit the exact session's task/project/runtime
                // labels, but never another source/session label and never a
                // guessed worker display name.
                InboxOwnerKey::session_only(scope).and_then(|key| self.owners.get(&key).cloned())
            } else {
                None
            }
        });
        match owner {
            Some(owner) => {
                let runtime = if owner.runtime.trim().is_empty() {
                    source_runtime
                } else {
                    owner.runtime
                };
                let task = owner
                    .task
                    .filter(|task| !task.trim().is_empty())
                    .unwrap_or_else(|| derived_task_label(owner.project.as_deref(), &runtime));
                ResolvedOwner {
                    task,
                    project: owner.project,
                    runtime,
                    worker_name: owner.worker_name,
                    worker_scope,
                }
            }
            None => ResolvedOwner {
                task: if scope.session_id.is_some() {
                    if worker_scope {
                        "Worker outside catalog".into()
                    } else {
                        "Session outside catalog".into()
                    }
                } else {
                    "Source collection".into()
                },
                project: None,
                runtime: source_runtime,
                worker_name: None,
                worker_scope,
            },
        }
    }
}

/// Typed native-return presentation state mirroring the ER-05 route states.
/// The caller maps the exact ER-05 `RouteState` into this neutral vocabulary.
/// Only `VerifiedLiveTarget` permits a live-return action; every other state
/// stays explicitly distinct and never guesses a terminal.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum InboxNativeReturn {
    #[default]
    Unknown,
    VerifiedLiveTarget,
    SafeResumeCopyFallback,
    AmbiguousTarget {
        candidates: usize,
    },
    UnsupportedWorker,
    UnsupportedSource,
    UnavailablePlatform {
        copy_fallback: bool,
    },
    StaleEvidence {
        target_vanished: bool,
        copy_fallback: bool,
    },
}

impl InboxNativeReturn {
    /// True only for a uniquely verified live target. No other state may be
    /// presented as a live native return.
    pub fn offers_verified_live_target(&self) -> bool {
        matches!(self, Self::VerifiedLiveTarget)
    }

    /// True only when the typed state explicitly offers a copy-only fallback.
    pub fn allows_copy_fallback(&self) -> bool {
        matches!(self, Self::SafeResumeCopyFallback)
            || matches!(
                self,
                Self::UnavailablePlatform {
                    copy_fallback: true
                } | Self::StaleEvidence {
                    copy_fallback: true,
                    ..
                }
            )
    }

    /// Operator-safe limitation note, or `None` for a verified live target.
    /// Never contains a command, path, payload or raw target identifier.
    pub fn limitation_note(&self) -> Option<&'static str> {
        match self {
            Self::Unknown => Some("No live terminal route was verified."),
            Self::VerifiedLiveTarget => None,
            Self::SafeResumeCopyFallback => {
                Some("No unique live terminal was verified; only a safe resume copy is offered.")
            }
            Self::AmbiguousTarget { .. } => {
                Some("Multiple live terminal targets matched; no terminal was selected.")
            }
            Self::UnsupportedWorker => {
                Some("This request belongs to a worker; its native terminal could not be verified.")
            }
            Self::UnsupportedSource => {
                Some("The native terminal route could not be verified for this source.")
            }
            Self::UnavailablePlatform { copy_fallback } => Some(if *copy_fallback {
                "Live terminal routing is unavailable; only a safe resume copy is offered."
            } else {
                "Live terminal routing is unavailable; no terminal was selected."
            }),
            Self::StaleEvidence {
                target_vanished,
                copy_fallback,
            } => Some(match (*target_vanished, *copy_fallback) {
                (true, true) => {
                    "The verified terminal target vanished; only a safe resume copy is offered."
                }
                (true, false) => "The verified terminal target vanished; no terminal was selected.",
                (false, _) => {
                    "The terminal target or request evidence changed; recheck before returning."
                }
            }),
        }
    }
}

/// Exact native-return lookup keyed by owner identity. A worker never inherits
/// a session's live route, and a session ID on another source never joins it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InboxRouteLookup {
    states: BTreeMap<InboxOwnerKey, InboxNativeReturn>,
}

impl InboxRouteLookup {
    pub fn insert(
        &mut self,
        source_id: impl Into<String>,
        session_id: impl Into<String>,
        worker_id: Option<&str>,
        state: InboxNativeReturn,
    ) {
        self.states
            .insert(InboxOwnerKey::new(source_id, session_id, worker_id), state);
    }

    pub fn state_for(&self, scope: &ExceptionScope) -> InboxNativeReturn {
        let Some(key) = InboxOwnerKey::from_scope(scope) else {
            return InboxNativeReturn::Unknown;
        };
        self.states.get(&key).cloned().unwrap_or_default()
    }
}

/// One safe next action per selected run. Actions describe an explicit
/// operator destination; none executes a command, approves a request or
/// creates a grant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxActionKind {
    InspectRequest,
    InspectRecordedFailure,
    InspectReviewChronology,
    OpenCollectionDiagnostics,
    VerifiedNativeReturn,
    CopySafeResumeFallback,
}

impl InboxActionKind {
    pub fn is_verified_native_return(self) -> bool {
        matches!(self, Self::VerifiedNativeReturn)
    }

    pub fn is_copy_only(self) -> bool {
        matches!(self, Self::CopySafeResumeFallback)
    }
}

/// Exact destination carried by an action so the app can open the selected
/// run or evidence without asking the operator to search by raw ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InboxActionTarget {
    Request {
        scope: ExceptionScope,
        fact: Option<FactRef>,
    },
    RecordedFailure {
        scope: ExceptionScope,
        evidence: Vec<EvidenceReference>,
    },
    ReviewChronology {
        scope: ExceptionScope,
        evidence: Vec<EvidenceReference>,
    },
    CollectionDiagnostics {
        scope: ExceptionScope,
    },
    VerifiedNativeReturn {
        scope: ExceptionScope,
    },
    SafeResumeCopy {
        scope: ExceptionScope,
    },
}

impl InboxActionTarget {
    pub fn scope(&self) -> &ExceptionScope {
        match self {
            Self::Request { scope, .. }
            | Self::RecordedFailure { scope, .. }
            | Self::ReviewChronology { scope, .. }
            | Self::CollectionDiagnostics { scope }
            | Self::VerifiedNativeReturn { scope }
            | Self::SafeResumeCopy { scope } => scope,
        }
    }

    /// Exact evidence references carried for failure/chronology inspection.
    pub fn evidence(&self) -> &[EvidenceReference] {
        match self {
            Self::RecordedFailure { evidence, .. } | Self::ReviewChronology { evidence, .. } => {
                evidence
            }
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxAction {
    pub kind: InboxActionKind,
    pub label: String,
    pub target: InboxActionTarget,
    pub copy_only: bool,
    /// `true` for a live native return or copy-only handoff, which the caller
    /// must recheck immediately through ER-05 before presenting it.
    pub recheck_before_handoff: bool,
}

/// Latest relevant fact selected from the candidate's exact evidence refs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxFact {
    pub kind: EvidenceReferenceKind,
    pub role: EvidenceReferenceRole,
    pub summary: String,
    pub fact: Option<FactRef>,
    pub observed_at_unix_ns: Option<u64>,
    pub human_time: String,
}

/// One presenter item. Ordinary rendering shows task/owner/reason/latest
/// fact/action/time; technical references are rendered only behind `#`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxItem {
    pub id: ExceptionCandidateId,
    pub category: ExceptionCategory,
    pub kind: ExceptionKind,
    pub scope: ExceptionScope,
    pub task: String,
    pub owner: String,
    pub reason: String,
    pub latest_fact: InboxFact,
    pub action: InboxAction,
    pub notes: Vec<String>,
    pub route_note: Option<&'static str>,
    pub human_time: String,
    pub observed_at_unix_ns: Option<u64>,
    pub snapshot_id: Option<ReadSnapshot>,
    pub coverage_partial: bool,
    pub evidence_truncated: bool,
    pub evidence: Vec<EvidenceReference>,
    pub technical_references: Vec<MetricRow>,
    pub native_return: InboxNativeReturn,
}

impl InboxItem {
    fn apply_native_return(&mut self, route: InboxNativeReturn) {
        let route = effective_route(&self.scope, route);
        self.native_return = route.clone();
        if matches!(
            self.kind,
            ExceptionKind::PendingRequest | ExceptionKind::AgentRunning
        ) {
            self.route_note = route.limitation_note();
            self.action = build_action(self.kind, &self.scope, &route, &self.evidence);
        }
    }
}

fn route_relevant(kind: ExceptionKind) -> bool {
    matches!(
        kind,
        ExceptionKind::PendingRequest | ExceptionKind::AgentRunning
    )
}

/// A worker never inherits or receives a verified live main-session route.
fn effective_route(scope: &ExceptionScope, route: InboxNativeReturn) -> InboxNativeReturn {
    if scope.worker_id.is_some() && route.offers_verified_live_target() {
        InboxNativeReturn::UnsupportedWorker
    } else {
        route
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InboxCounts {
    pub working: usize,
    pub needs_response: usize,
    pub ready_for_review: usize,
    pub collection_attention: usize,
}

impl InboxCounts {
    /// Visible All-queue runs. Capture checks have their own filter so they do
    /// not crowd out the run the operator is trying to review.
    pub fn total(self) -> usize {
        self.working + self.needs_response + self.ready_for_review
    }

    fn add(&mut self, category: ExceptionCategory) {
        match category {
            ExceptionCategory::Working => self.working += 1,
            ExceptionCategory::NeedsResponse => self.needs_response += 1,
            ExceptionCategory::ReadyForReview => self.ready_for_review += 1,
            ExceptionCategory::CollectionAttention => self.collection_attention += 1,
        }
    }
}

/// Bounded presenter queue built from one ER-02 reduction. Order is the
/// reduction's running-first bounded order; the state machine freezes it while
/// the operator navigates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxQueue {
    items: BTreeMap<ExceptionCandidateId, InboxItem>,
    order: Vec<ExceptionCandidateId>,
    coverage: ExceptionSelectionCoverage,
    counts: InboxCounts,
}

impl InboxQueue {
    /// Build one row per recorded run. The kernel keeps separate exception
    /// candidates so evidence stays exact; a human review queue must not show
    /// the same session repeatedly under Working, Review and Capture.
    pub fn build(
        reduction: &ExceptionReduction,
        catalog: &InboxCatalog,
        routes: &InboxRouteLookup,
    ) -> Self {
        let mut groups: BTreeMap<RunGroupKey, Vec<&ExceptionCandidate>> = BTreeMap::new();
        for candidate in reduction.candidates.iter().take(MAX_EXCEPTION_CANDIDATES) {
            groups
                .entry(run_group_key(candidate))
                .or_default()
                .push(candidate);
        }
        let mut rows = Vec::with_capacity(groups.len());
        for candidates in groups.into_values() {
            let collection = candidates
                .iter()
                .copied()
                .find(|candidate| candidate.kind == ExceptionKind::IncompleteCaptureCoverage)
                .or_else(|| {
                    candidates.iter().copied().find(|candidate| {
                        candidate.kind == ExceptionKind::IncompleteSummaryCoverage
                    })
                });
            let primary = candidates
                .iter()
                .copied()
                .filter(|candidate| run_candidate_rank(candidate) < 3)
                .reduce(|current, next| {
                    if prefer_run_candidate(current, next) {
                        next
                    } else {
                        current
                    }
                });
            if let Some(primary) = primary {
                rows.push(build_item(primary, catalog, routes, collection));
            }
            if let Some(collection) = collection {
                // Run and capture are separate filters. Keep the coverage row
                // reachable in Capture without duplicating it in All.
                rows.push(build_item(collection, catalog, routes, None));
            }
        }
        rows.sort_by(compare_inbox_items);
        let mut items = BTreeMap::new();
        let mut order = Vec::with_capacity(rows.len());
        let mut counts = InboxCounts::default();
        for item in rows {
            counts.add(item.category);
            order.push(item.id.clone());
            items.insert(item.id.clone(), item);
        }
        Self {
            items,
            order,
            coverage: reduction.coverage.clone(),
            counts,
        }
    }

    pub fn item(&self, id: &ExceptionCandidateId) -> Option<&InboxItem> {
        self.items.get(id)
    }

    pub fn items(&self) -> impl Iterator<Item = &InboxItem> {
        self.order.iter().filter_map(|id| self.items.get(id))
    }

    pub fn order(&self) -> &[ExceptionCandidateId] {
        &self.order
    }

    pub fn coverage(&self) -> &ExceptionSelectionCoverage {
        &self.coverage
    }

    pub fn counts(&self) -> InboxCounts {
        self.counts
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn has_incomplete_candidate_coverage(&self) -> bool {
        self.items.values().any(|item| item.coverage_partial)
    }

    pub(super) fn set_route(
        &mut self,
        id: &ExceptionCandidateId,
        route: InboxNativeReturn,
    ) -> bool {
        let Some(item) = self.items.get_mut(id) else {
            return false;
        };
        item.apply_native_return(route);
        true
    }
}

type RunGroupKey = (String, Option<String>, Option<String>);

fn run_group_key(candidate: &ExceptionCandidate) -> RunGroupKey {
    (
        candidate.scope.source_id.as_str().to_owned(),
        candidate.scope.session_id.clone(),
        candidate.scope.worker_id.clone(),
    )
}

fn run_candidate_rank(candidate: &ExceptionCandidate) -> u8 {
    match candidate.kind {
        ExceptionKind::PendingRequest => 0,
        ExceptionKind::AgentRunning => 1,
        ExceptionKind::IncompleteSummaryCoverage | ExceptionKind::IncompleteCaptureCoverage => 3,
        _ => 2,
    }
}

fn ready_candidate_rank(kind: ExceptionKind) -> u8 {
    match kind {
        ExceptionKind::AgentFailed | ExceptionKind::AgentInterrupted => 0,
        ExceptionKind::RecordedCheckFailed | ExceptionKind::RecordedToolFailed => 1,
        ExceptionKind::AgentCompletedWithStaleCheck => 2,
        ExceptionKind::AgentCompleted => 3,
        _ => 4,
    }
}

/// Prefer a blocking request, then an active run, then the latest review
/// candidate. Capture coverage joins as supporting detail instead of a
/// duplicate run row. This ordering belongs to the human queue, not to the
/// exact kernel evidence identities.
fn prefer_run_candidate(current: &ExceptionCandidate, next: &ExceptionCandidate) -> bool {
    let current_rank = run_candidate_rank(current);
    let next_rank = run_candidate_rank(next);
    if next_rank != current_rank {
        return next_rank < current_rank;
    }
    if next_rank == 2 {
        let current_time = current.observed_at_unix_ns.unwrap_or(0);
        let next_time = next.observed_at_unix_ns.unwrap_or(0);
        if next_time != current_time {
            return next_time > current_time;
        }
        let current_kind = ready_candidate_rank(current.kind);
        let next_kind = ready_candidate_rank(next.kind);
        if next_kind != current_kind {
            return next_kind < current_kind;
        }
    }
    false
}

fn inbox_category_rank(category: ExceptionCategory) -> u8 {
    match category {
        ExceptionCategory::NeedsResponse => 0,
        ExceptionCategory::ReadyForReview => 1,
        ExceptionCategory::Working => 2,
        ExceptionCategory::CollectionAttention => 3,
    }
}

fn compare_inbox_items(left: &InboxItem, right: &InboxItem) -> std::cmp::Ordering {
    inbox_category_rank(left.category)
        .cmp(&inbox_category_rank(right.category))
        .then_with(|| {
            if left.category == ExceptionCategory::NeedsResponse {
                left.observed_at_unix_ns
                    .unwrap_or(u64::MAX)
                    .cmp(&right.observed_at_unix_ns.unwrap_or(u64::MAX))
            } else if left.category == ExceptionCategory::CollectionAttention {
                left.scope
                    .session_id
                    .is_none()
                    .cmp(&right.scope.session_id.is_none())
            } else {
                right
                    .observed_at_unix_ns
                    .unwrap_or(0)
                    .cmp(&left.observed_at_unix_ns.unwrap_or(0))
            }
        })
        .then_with(|| left.task.cmp(&right.task))
        .then_with(|| left.owner.cmp(&right.owner))
        .then_with(|| left.id.cmp(&right.id))
}

fn build_item(
    candidate: &ExceptionCandidate,
    catalog: &InboxCatalog,
    routes: &InboxRouteLookup,
    related_capture: Option<&ExceptionCandidate>,
) -> InboxItem {
    let resolved = catalog.resolve(&candidate.scope);
    let owner_line = resolved.owner_line();
    let route = effective_route(&candidate.scope, routes.state_for(&candidate.scope));
    let mut reason = base_reason(candidate);
    if candidate.kind == ExceptionKind::PendingRequest
        && matches!(
            route,
            InboxNativeReturn::StaleEvidence {
                target_vanished: true,
                ..
            }
        )
    {
        reason.push_str("; native target vanished");
    }
    // Ordinary reasons stay bounded to the narrow decision line; capture
    // details remain distinct in notes and in the Capture filter.
    let action = build_action(
        candidate.kind,
        &candidate.scope,
        &route,
        &candidate.evidence,
    );
    let mut notes = Vec::new();
    collect_coverage_notes(candidate, &mut notes);
    if let Some(capture) = related_capture {
        notes.push(related_capture_note(capture));
    }
    if candidate.evidence_truncated {
        notes.push("Additional evidence references were omitted by the bound.".into());
    }
    let latest_fact = latest_fact(candidate);
    let observed_at = candidate
        .observed_at_unix_ns
        .or(latest_fact.observed_at_unix_ns);
    let human = human_time(observed_at);
    let technical_references = technical_references(candidate);
    InboxItem {
        id: candidate.id.clone(),
        category: candidate.category,
        kind: candidate.kind,
        scope: candidate.scope.clone(),
        task: resolved.task,
        owner: owner_line,
        reason,
        latest_fact,
        action,
        notes,
        route_note: route_relevant(candidate.kind)
            .then(|| route.limitation_note())
            .flatten(),
        human_time: human,
        observed_at_unix_ns: observed_at,
        snapshot_id: candidate.snapshot_id,
        coverage_partial: candidate_coverage_partial(candidate),
        evidence_truncated: candidate.evidence_truncated,
        evidence: candidate.evidence.clone(),
        technical_references,
        native_return: route,
    }
}

fn base_reason(candidate: &ExceptionCandidate) -> String {
    let worker = candidate.scope.worker_id.is_some();
    match candidate.kind {
        ExceptionKind::PendingRequest => {
            let (request_reason, request_kind, seen) = match &candidate.detail {
                ExceptionDetail::PendingRequest { reason, kind, seen } => (*reason, *kind, *seen),
                _ => (PendingRequestReason::Recorded, None, None),
            };
            let mut base = match request_reason {
                PendingRequestReason::Approval => "Waiting for approval".to_owned(),
                PendingRequestReason::UserInput => "Waiting for your input".to_owned(),
                PendingRequestReason::Recorded => "Waiting for your reply".to_owned(),
            };
            if let Some(kind) = request_kind {
                let kind = match kind {
                    NativeRequestKind::Approval => "approval",
                    NativeRequestKind::UserInput => "user input",
                };
                let already_named = matches!(
                    (request_reason, kind),
                    (PendingRequestReason::Approval, "approval")
                        | (PendingRequestReason::UserInput, "user input")
                );
                if !already_named {
                    base.push_str(&format!(" ({kind})"));
                }
            }
            if seen == Some(true) {
                base.push_str(" · still open");
            }
            base
        }
        ExceptionKind::AgentRunning => {
            if worker {
                "Worker is working".into()
            } else {
                "Working".into()
            }
        }
        ExceptionKind::AgentCompleted => {
            let verification = match &candidate.detail {
                ExceptionDetail::Completed { verification, .. } => *verification,
                _ => VerificationStatus::Unknown,
            };
            match verification {
                VerificationStatus::Passed => "Tests passed".into(),
                VerificationStatus::Failed => "Completed with a failed check".into(),
                VerificationStatus::Stale => "Check passed before a later change".into(),
                VerificationStatus::Unknown => "Completed · no check result recorded".into(),
            }
        }
        ExceptionKind::AgentCompletedWithStaleCheck => "Check passed before a later change".into(),
        ExceptionKind::AgentFailed => {
            if worker {
                "Worker run failed".into()
            } else {
                "Run failed".into()
            }
        }
        ExceptionKind::AgentInterrupted => {
            if worker {
                "Worker run interrupted".into()
            } else {
                "Run interrupted".into()
            }
        }
        ExceptionKind::RecordedCheckFailed => {
            if worker {
                "Worker check failed".into()
            } else {
                "Check failed".into()
            }
        }
        ExceptionKind::RecordedToolFailed => {
            let action_kind = match &candidate.detail {
                ExceptionDetail::RecordedToolFailed { action_kind, .. } => Some(*action_kind),
                _ => None,
            };
            let label = match action_kind {
                Some(WorkActionKind::Command) => "command",
                Some(WorkActionKind::FileOperation) => "file operation",
                Some(WorkActionKind::FileEdit) => "file edit",
                Some(WorkActionKind::FileChange) => "file change",
                Some(WorkActionKind::Mcp) => "MCP call",
                Some(WorkActionKind::Permission) => "permission check",
                _ => "tool",
            };
            if worker {
                format!("Worker {label} failed")
            } else {
                format!("{label} failed")
            }
        }
        ExceptionKind::IncompleteSummaryCoverage => "Some evidence is incomplete".into(),
        ExceptionKind::IncompleteCaptureCoverage => capture_reason_summary(candidate),
    }
}

fn capture_reason_summary(candidate: &ExceptionCandidate) -> String {
    let ExceptionCandidateCoverage::Capture {
        state,
        classes,
        reasons,
        ..
    } = &candidate.coverage
    else {
        return "Capture needs attention".into();
    };
    if reasons.contains(&CaptureReason::PermissionDenied)
        || classes
            .iter()
            .any(|class| class.reasons.contains(&CaptureReason::PermissionDenied))
    {
        return "Capture permission denied".into();
    }
    if reasons.contains(&CaptureReason::MetadataOnly)
        || classes
            .iter()
            .any(|class| class.reasons.contains(&CaptureReason::MetadataOnly))
    {
        return "Metadata-only · output not captured".into();
    }
    if reasons.contains(&CaptureReason::CollectorDelayed)
        || classes
            .iter()
            .any(|class| class.reasons.contains(&CaptureReason::CollectorDelayed))
    {
        return "Collector delayed".into();
    }
    if reasons.contains(&CaptureReason::SourceUnavailable)
        || reasons.contains(&CaptureReason::SourceReadFailed)
    {
        return "Source unavailable".into();
    }
    if reasons.contains(&CaptureReason::UnsupportedBySource) || *state == CaptureState::Unsupported
    {
        return "Capture not supported".into();
    }
    if reasons.contains(&CaptureReason::RevisionLinkageUnavailable) {
        return "Revision not recorded".into();
    }
    if reasons.contains(&CaptureReason::BackfillLimited)
        || reasons.contains(&CaptureReason::PageLimited)
        || reasons.contains(&CaptureReason::CollectionLimited)
    {
        return "Older history limited".into();
    }
    match state {
        CaptureState::Captured => "Capture needs attention".into(),
        CaptureState::Partial => "Capture is partial".into(),
        CaptureState::MetadataOnly => "Metadata-only · output not captured".into(),
        CaptureState::Unsupported => "Capture not supported".into(),
        CaptureState::Unavailable => "Capture unavailable".into(),
        CaptureState::Unknown => "Capture status unknown".into(),
    }
}

fn related_capture_note(capture: &ExceptionCandidate) -> String {
    let detail = capture_reason_summary(capture);
    format!("Capture attention: {detail}")
}

fn build_action(
    kind: ExceptionKind,
    scope: &ExceptionScope,
    route: &InboxNativeReturn,
    evidence: &[EvidenceReference],
) -> InboxAction {
    let scope = scope.clone();
    let target = |kind: InboxActionKind| match kind {
        InboxActionKind::InspectRequest => InboxActionTarget::Request {
            scope: scope.clone(),
            fact: evidence
                .iter()
                .find(|reference| reference.kind == EvidenceReferenceKind::Request)
                .map(|reference| reference.fact.clone()),
        },
        InboxActionKind::InspectRecordedFailure => InboxActionTarget::RecordedFailure {
            scope: scope.clone(),
            evidence: evidence.to_vec(),
        },
        InboxActionKind::InspectReviewChronology => InboxActionTarget::ReviewChronology {
            scope: scope.clone(),
            evidence: evidence.to_vec(),
        },
        InboxActionKind::OpenCollectionDiagnostics => InboxActionTarget::CollectionDiagnostics {
            scope: scope.clone(),
        },
        InboxActionKind::VerifiedNativeReturn => InboxActionTarget::VerifiedNativeReturn {
            scope: scope.clone(),
        },
        InboxActionKind::CopySafeResumeFallback => InboxActionTarget::SafeResumeCopy {
            scope: scope.clone(),
        },
    };
    let make = |kind: InboxActionKind, label: &str| InboxAction {
        kind,
        label: label.to_owned(),
        target: target(kind),
        copy_only: kind.is_copy_only(),
        recheck_before_handoff: kind.is_verified_native_return() || kind.is_copy_only(),
    };
    match kind {
        ExceptionKind::PendingRequest => {
            if route.offers_verified_live_target() {
                make(InboxActionKind::VerifiedNativeReturn, "Return to the agent")
            } else if route.allows_copy_fallback() {
                make(
                    InboxActionKind::CopySafeResumeFallback,
                    "Copy resume command",
                )
            } else {
                make(InboxActionKind::InspectRequest, "Read the request")
            }
        }
        ExceptionKind::AgentRunning => {
            if route.offers_verified_live_target() {
                make(InboxActionKind::VerifiedNativeReturn, "Return to the agent")
            } else {
                make(
                    InboxActionKind::InspectReviewChronology,
                    crate::decision_commands::DecisionRoute::label(
                        crate::decision_commands::DecisionRoute::ChronologicalReview,
                    ),
                )
            }
        }
        ExceptionKind::RecordedCheckFailed | ExceptionKind::RecordedToolFailed => make(
            InboxActionKind::InspectRecordedFailure,
            crate::decision_commands::DecisionRoute::label(
                crate::decision_commands::DecisionRoute::RecordedFailure,
            ),
        ),
        ExceptionKind::AgentFailed | ExceptionKind::AgentInterrupted => make(
            InboxActionKind::InspectRecordedFailure,
            crate::decision_commands::DecisionRoute::label(
                crate::decision_commands::DecisionRoute::RecordedFailure,
            ),
        ),
        ExceptionKind::AgentCompleted | ExceptionKind::AgentCompletedWithStaleCheck => make(
            InboxActionKind::InspectReviewChronology,
            crate::decision_commands::DecisionRoute::label(
                crate::decision_commands::DecisionRoute::ChronologicalReview,
            ),
        ),
        ExceptionKind::IncompleteSummaryCoverage | ExceptionKind::IncompleteCaptureCoverage => {
            make(
                InboxActionKind::OpenCollectionDiagnostics,
                "Check capture status",
            )
        }
    }
}

fn candidate_coverage_partial(candidate: &ExceptionCandidate) -> bool {
    match &candidate.coverage {
        ExceptionCandidateCoverage::Summary {
            state,
            page_truncated,
            collection_truncated,
            ..
        } => {
            matches!(
                state,
                CoverageState::Partial | CoverageState::Unknown | CoverageState::Withheld
            ) || *page_truncated
                || *collection_truncated
        }
        ExceptionCandidateCoverage::Capture {
            state,
            evidence_state,
            page_truncated,
            collection_truncated,
            classes_truncated,
            classes,
            ..
        } => {
            *state != CaptureState::Captured
                || *evidence_state != CoverageState::Complete
                || *page_truncated
                || *collection_truncated
                || *classes_truncated
                || classes
                    .iter()
                    .any(|class| class.state != CaptureState::Captured)
        }
    }
}

fn collect_coverage_notes(candidate: &ExceptionCandidate, notes: &mut Vec<String>) {
    match &candidate.coverage {
        ExceptionCandidateCoverage::Summary {
            state,
            page_truncated,
            collection_truncated,
            reasons,
        } => {
            match state {
                CoverageState::Complete => {}
                CoverageState::Partial => notes.push("Summary evidence is partial.".into()),
                CoverageState::Unknown => {
                    notes.push("Summary evidence coverage is unknown.".into())
                }
                CoverageState::Withheld => {
                    notes.push("Summary evidence coverage is withheld.".into())
                }
                CoverageState::NotApplicable => {}
            }
            if *page_truncated {
                notes.push("Earlier observations were omitted by the page bound.".into());
            }
            if *collection_truncated {
                notes.push("Collection limit reached; newer records may be missing.".into());
            }
            for reason in reasons {
                let text = match reason {
                    CoverageReason::EarlierObservationsOmitted => {
                        "Earlier observations omitted (bounded page)."
                    }
                    CoverageReason::CollectionLimitReached => "Collection limit reached.",
                    CoverageReason::PendingStatusUnknown => "Pending request status unknown.",
                };
                if !notes.iter().any(|note| note == text) {
                    notes.push(text.into());
                }
            }
        }
        ExceptionCandidateCoverage::Capture {
            state,
            evidence_state,
            page_truncated,
            collection_truncated,
            classes_truncated,
            classes,
            reasons,
        } => {
            if *state != CaptureState::Captured {
                notes.push(format!("Capture state: {}.", capture_state_label(*state)));
            }
            match evidence_state {
                CoverageState::Complete => {}
                CoverageState::Partial => notes.push("Capture page is partial.".into()),
                CoverageState::Unknown => {
                    notes.push("Capture evidence coverage is unknown.".into())
                }
                CoverageState::Withheld => {
                    notes.push("Capture evidence coverage is withheld.".into())
                }
                CoverageState::NotApplicable => {}
            }
            if *page_truncated {
                notes.push("Capture page is bounded; earlier records may be omitted.".into());
            }
            if *collection_truncated {
                notes
                    .push("Capture collection limit reached; newer records may be missing.".into());
            }
            if *classes_truncated {
                notes.push("Additional capture classes were omitted by the bound.".into());
            }
            for class in classes {
                if class.state == CaptureState::Captured
                    && matches!(class.observed, SummaryValue::Known(_))
                    && matches!(class.expected, SummaryValue::Known(_))
                {
                    continue;
                }
                notes.push(capture_class_note(class));
            }
            for reason in reasons {
                let text = format!("Capture reason: {}.", capture_reason_label(*reason));
                if !notes.iter().any(|note| note == &text) {
                    notes.push(text);
                }
            }
            if reasons.contains(&CaptureReason::PermissionDenied)
                || classes
                    .iter()
                    .any(|class| class.reasons.contains(&CaptureReason::PermissionDenied))
            {
                notes.push(
                    "Permission denied limits capture; review existing content grant controls (no new grant)."
                        .into(),
                );
            }
            if reasons.contains(&CaptureReason::MetadataOnly)
                || classes
                    .iter()
                    .any(|class| class.reasons.contains(&CaptureReason::MetadataOnly))
            {
                notes.push(
                    "Raw output was not captured; metadata-only remains distinct from missing."
                        .into(),
                );
            }
            if reasons.contains(&CaptureReason::CollectorDelayed)
                || classes
                    .iter()
                    .any(|class| class.reasons.contains(&CaptureReason::CollectorDelayed))
            {
                notes.push(
                    "Collector delayed; explicit collection is required and saved snapshots stay unchanged."
                        .into(),
                );
            }
        }
    }
    if let SummaryValue::Known(code) = &candidate.recorded_reason {
        notes.push(format!("Recorded reason: {code}."));
    } else if matches!(candidate.recorded_reason, SummaryValue::Withheld) {
        notes.push("Recorded reason withheld.".into());
    }
}

fn capture_class_note(class: &CaptureClassCoverage) -> String {
    let mut text = format!(
        "{}: {}",
        capture_class_label(class.class),
        capture_state_label(class.state)
    );
    if class.state != CaptureState::Unsupported {
        let observed = known_u64(&class.observed);
        let expected = known_u64(&class.expected);
        match (observed, expected) {
            (Some(observed), Some(expected)) => {
                text.push_str(&format!(" ({observed} of {expected})"));
            }
            (Some(observed), None) => text.push_str(&format!(" ({observed} recorded)")),
            (None, Some(expected)) => text.push_str(&format!(" (of {expected})")),
            (None, None) => {}
        }
    }
    if !class.reasons.is_empty() {
        let reasons = class
            .reasons
            .iter()
            .map(|reason| capture_reason_label(*reason))
            .collect::<Vec<_>>()
            .join(", ");
        text.push_str(&format!("; {reasons}"));
    }
    text.push('.');
    text
}

fn known_u64(value: &SummaryValue<u64>) -> Option<u64> {
    match value {
        SummaryValue::Known(value) | SummaryValue::Partial(value) => Some(*value),
        _ => None,
    }
}

fn capture_class_label(class: CaptureClass) -> &'static str {
    match class {
        CaptureClass::Prompts => "Prompts",
        CaptureClass::Commands => "Commands",
        CaptureClass::Checks => "Checks",
        CaptureClass::ReportedEdits => "Reported edits",
        CaptureClass::DelegatedWorkerLinks => "Delegated worker links",
        CaptureClass::RevisionLinks => "Revision links",
    }
}

fn capture_state_label(state: CaptureState) -> &'static str {
    match state {
        CaptureState::Captured => "captured",
        CaptureState::Partial => "partial",
        CaptureState::MetadataOnly => "metadata only",
        CaptureState::Unsupported => "unsupported",
        CaptureState::Unavailable => "unavailable",
        CaptureState::Unknown => "unknown",
    }
}

fn capture_reason_label(reason: CaptureReason) -> &'static str {
    match reason {
        CaptureReason::MetadataOnly => "metadata only",
        CaptureReason::UnsupportedBySource => "unsupported by source",
        CaptureReason::SourceUnavailable => "source unavailable",
        CaptureReason::PermissionDenied => "permission denied",
        CaptureReason::CollectorDelayed => "collector delayed",
        CaptureReason::SourceReadFailed => "source read failed",
        CaptureReason::BackfillLimited => "backfill limited",
        CaptureReason::PageLimited => "page limited",
        CaptureReason::CollectionLimited => "collection limited",
        CaptureReason::RevisionLinkageUnavailable => "revision linkage unavailable",
        CaptureReason::Unknown => "unknown",
    }
}

fn latest_fact(candidate: &ExceptionCandidate) -> InboxFact {
    let selected = candidate
        .evidence
        .iter()
        .max_by(|left, right| compare_evidence(left, right));
    match selected {
        Some(reference) => {
            let observed = reference
                .fact
                .observed_at_unix_ns
                .filter(|value| *value != 0)
                .or(candidate.observed_at_unix_ns);
            InboxFact {
                kind: reference.kind,
                role: reference.role,
                summary: latest_fact_summary(candidate, reference),
                fact: Some(reference.fact.clone()),
                observed_at_unix_ns: observed,
                human_time: human_time(observed),
            }
        }
        None => {
            let observed = candidate.observed_at_unix_ns;
            InboxFact {
                kind: EvidenceReferenceKind::CoverageGap,
                role: EvidenceReferenceRole::Primary,
                summary: if candidate.kind == ExceptionKind::IncompleteCaptureCoverage {
                    "Capture coverage projection".into()
                } else {
                    "Summary coverage projection".into()
                },
                fact: None,
                observed_at_unix_ns: observed,
                human_time: human_time(observed),
            }
        }
    }
}

fn compare_evidence(left: &EvidenceReference, right: &EvidenceReference) -> std::cmp::Ordering {
    let left_time = left.fact.observed_at_unix_ns.filter(|value| *value != 0);
    let right_time = right.fact.observed_at_unix_ns.filter(|value| *value != 0);
    (
        left_time.is_some(),
        left_time.unwrap_or(0),
        role_rank(left.role),
        kind_rank(left.kind),
        &left.fact.event_id,
        left.fact.revision,
    )
        .cmp(&(
            right_time.is_some(),
            right_time.unwrap_or(0),
            role_rank(right.role),
            kind_rank(right.kind),
            &right.fact.event_id,
            right.fact.revision,
        ))
}

fn role_rank(role: EvidenceReferenceRole) -> u8 {
    match role {
        EvidenceReferenceRole::Primary => 3,
        EvidenceReferenceRole::Contradicting => 2,
        EvidenceReferenceRole::Supporting => 1,
        EvidenceReferenceRole::Context => 0,
    }
}

fn kind_rank(kind: EvidenceReferenceKind) -> u8 {
    match kind {
        EvidenceReferenceKind::Request => 9,
        EvidenceReferenceKind::Outcome => 8,
        EvidenceReferenceKind::Failure => 7,
        EvidenceReferenceKind::Check => 6,
        EvidenceReferenceKind::Change => 5,
        EvidenceReferenceKind::RequestResolution => 4,
        EvidenceReferenceKind::ArtifactRevision => 3,
        EvidenceReferenceKind::ArtifactLink => 2,
        EvidenceReferenceKind::Diagnostic => 1,
        EvidenceReferenceKind::CoverageGap => 0,
    }
}

fn latest_fact_summary(candidate: &ExceptionCandidate, reference: &EvidenceReference) -> String {
    match reference.kind {
        EvidenceReferenceKind::Request => match &candidate.detail {
            ExceptionDetail::PendingRequest { reason, .. } => match reason {
                PendingRequestReason::Approval => "Approval request awaiting response".into(),
                PendingRequestReason::UserInput => "Input request awaiting response".into(),
                PendingRequestReason::Recorded => "Request awaiting response".into(),
            },
            _ => "Request awaiting response".into(),
        },
        EvidenceReferenceKind::Outcome => match &candidate.detail {
            ExceptionDetail::Lifecycle { state } => match state {
                OutcomeState::Running => "Run reported working".into(),
                OutcomeState::Completed => "Completion recorded".into(),
                OutcomeState::Failed => "Run reported failed".into(),
                OutcomeState::Interrupted => "Run interrupted".into(),
                _ => "Outcome recorded".into(),
            },
            ExceptionDetail::Completed { verification, .. } => match verification {
                VerificationStatus::Passed => "Recorded check passed".into(),
                VerificationStatus::Failed => "Recorded check failed".into(),
                VerificationStatus::Stale => "Passing check recorded before a later change".into(),
                VerificationStatus::Unknown => "Completion recorded; check status unknown".into(),
            },
            _ => "Outcome recorded".into(),
        },
        EvidenceReferenceKind::Check => match &candidate.detail {
            ExceptionDetail::RecordedCheckFailed { category } => match category.as_deref() {
                Some("test" | "lint" | "build") => {
                    format!("Check failed ({})", category.as_deref().unwrap_or("other"))
                }
                _ => "Check failed".into(),
            },
            ExceptionDetail::Completed { verification, .. } => match verification {
                VerificationStatus::Passed => "Recorded check passed".into(),
                VerificationStatus::Failed => "Recorded check failed".into(),
                VerificationStatus::Stale => "Recorded check predates a later reported edit".into(),
                VerificationStatus::Unknown => "Check recorded".into(),
            },
            _ => "Check recorded".into(),
        },
        EvidenceReferenceKind::Change => "Reported change recorded".into(),
        EvidenceReferenceKind::Failure => "Recorded tool failure".into(),
        EvidenceReferenceKind::RequestResolution => "Request resolution recorded".into(),
        EvidenceReferenceKind::Diagnostic => "Diagnostic recorded".into(),
        EvidenceReferenceKind::ArtifactRevision => "Artifact revision recorded".into(),
        EvidenceReferenceKind::ArtifactLink => "Artifact link recorded".into(),
        EvidenceReferenceKind::CoverageGap => "Coverage gap recorded".into(),
    }
}

fn technical_references(candidate: &ExceptionCandidate) -> Vec<MetricRow> {
    let mut rows = Vec::new();
    let mut push = |label: &str, value: String| {
        if !value.is_empty()
            && !rows
                .iter()
                .any(|row: &MetricRow| row.label == label && row.value == value)
        {
            rows.push(MetricRow {
                label: label.to_owned(),
                value,
            });
        }
    };
    push("Source", candidate.scope.source_id.as_str().to_owned());
    if let Some(session) = &candidate.scope.session_id {
        push("Session", session.clone());
    }
    if let Some(worker) = &candidate.scope.worker_id {
        push("Worker", worker.clone());
    }
    if let Some(turn) = &candidate.scope.turn_id {
        push("Turn", turn.clone());
    }
    match &candidate.id.anchor {
        ExceptionIdentityAnchor::Fact { event_id, revision } => {
            push("Event", event_id.clone());
            push("Revision", revision.to_string());
        }
        ExceptionIdentityAnchor::Coverage => push("Anchor", "coverage".into()),
    }
    if let Some(snapshot) = candidate.snapshot_id {
        push("Snapshot", snapshot.to_string());
    }
    let mut seen = std::collections::BTreeSet::new();
    for reference in &candidate.evidence {
        let key = (reference.fact.event_id.clone(), reference.fact.revision);
        if !seen.insert(key.clone()) {
            continue;
        }
        let label = format!("{} event", reference_kind_label(reference.kind));
        push(&label, format!("{} r{}", key.0, key.1));
        if let Some(operation) = &reference.fact.operation_id {
            push(
                &format!("{} operation", reference_kind_label(reference.kind)),
                operation.clone(),
            );
        }
    }
    rows
}

fn reference_kind_label(kind: EvidenceReferenceKind) -> &'static str {
    match kind {
        EvidenceReferenceKind::Request => "Request",
        EvidenceReferenceKind::RequestResolution => "Request resolution",
        EvidenceReferenceKind::Outcome => "Outcome",
        EvidenceReferenceKind::Check => "Check",
        EvidenceReferenceKind::Change => "Change",
        EvidenceReferenceKind::Failure => "Failure",
        EvidenceReferenceKind::Diagnostic => "Diagnostic",
        EvidenceReferenceKind::ArtifactRevision => "Artifact revision",
        EvidenceReferenceKind::ArtifactLink => "Artifact link",
        EvidenceReferenceKind::CoverageGap => "Coverage gap",
    }
}

/// Short queue labels. The full category names stay in the kernel contract;
/// this is the operator-facing vocabulary.
pub fn category_label(category: ExceptionCategory) -> &'static str {
    match category {
        ExceptionCategory::NeedsResponse => "Needs you",
        ExceptionCategory::Working => "Working",
        ExceptionCategory::ReadyForReview => "Review",
        ExceptionCategory::CollectionAttention => "Capture",
    }
}

/// Human names for evidence reference kinds in ordinary chronology rows.
pub fn evidence_kind_label(kind: EvidenceReferenceKind) -> &'static str {
    match kind {
        EvidenceReferenceKind::Request => "Request",
        EvidenceReferenceKind::RequestResolution => "Request resolution",
        EvidenceReferenceKind::Outcome => "Outcome",
        EvidenceReferenceKind::Check => "Check",
        EvidenceReferenceKind::Change => "Reported change",
        EvidenceReferenceKind::Failure => "Failure",
        EvidenceReferenceKind::Diagnostic => "Diagnostic",
        EvidenceReferenceKind::ArtifactRevision => "Artifact revision",
        EvidenceReferenceKind::ArtifactLink => "Artifact link",
        EvidenceReferenceKind::CoverageGap => "Coverage gap",
    }
}

pub(crate) fn evidence_line(reference: &EvidenceReference) -> String {
    format!(
        "{} · {}",
        evidence_kind_label(reference.kind),
        human_time(reference.fact.observed_at_unix_ns)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::exception_candidates::ExceptionScope;

    fn scope(session: &str) -> ExceptionScope {
        ExceptionScope {
            source_id: ExtensionId::parse("harness.synthetic-model").unwrap(),
            session_id: Some(session.into()),
            worker_id: None,
            turn_id: None,
        }
    }

    #[test]
    fn model_owner_task_fallback_uses_project_or_runtime_never_untitled() {
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.synthetic-model", "Pi");
        catalog.insert_owner(
            "harness.synthetic-model",
            "session-project",
            None,
            InboxOwner {
                task: None,
                project: Some("storefront".into()),
                runtime: "Pi".into(),
                worker_name: None,
            },
        );
        catalog.insert_owner(
            "harness.synthetic-model",
            "session-runtime",
            None,
            InboxOwner {
                task: Some("   ".into()),
                project: None,
                runtime: "Claude Code".into(),
                worker_name: None,
            },
        );
        catalog.insert_owner(
            "harness.synthetic-model",
            "session-bare",
            None,
            InboxOwner::default(),
        );
        catalog.insert_owner(
            "harness.synthetic-model",
            "session-unknown",
            None,
            InboxOwner {
                task: None,
                project: None,
                runtime: "Unknown runtime".into(),
                worker_name: None,
            },
        );
        let project = catalog.resolve(&scope("session-project"));
        assert_eq!(project.task, "storefront run");
        assert_eq!(project.owner_line(), "storefront · Pi");
        let runtime = catalog.resolve(&scope("session-runtime"));
        assert_eq!(runtime.task, "Claude Code run");
        let bare = catalog.resolve(&scope("session-bare"));
        assert_eq!(bare.task, "Pi run");
        assert_eq!(bare.owner_line(), "Pi");
        let unknown = catalog.resolve(&scope("session-unknown"));
        assert_eq!(unknown.task, "Recorded run");
        for resolved in [&project, &runtime, &bare, &unknown] {
            assert!(!resolved.task.contains("Untitled"));
        }
    }

    #[test]
    fn model_twenty_four_anonymous_owners_keep_separate_keys_and_labels() {
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.synthetic-model", "Pi");
        let mut keys = std::collections::BTreeSet::new();
        let mut tasks = Vec::new();
        for index in 0..24 {
            let session = format!("anonymous-{index}");
            catalog.insert_owner(
                "harness.synthetic-model",
                &session,
                None,
                InboxOwner {
                    task: None,
                    project: Some("payments-api".into()),
                    runtime: "Pi".into(),
                    worker_name: None,
                },
            );
            let key = InboxOwnerKey::new("harness.synthetic-model", &session, None);
            keys.insert(key);
            let resolved = catalog.resolve(&scope(&session));
            assert!(!resolved.task.contains("Untitled"));
            tasks.push(resolved.task);
        }
        assert_eq!(keys.len(), 24);
        assert_eq!(tasks.len(), 24);
        assert!(tasks.iter().all(|task| task == "payments-api run"));
    }
}
