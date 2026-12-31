//! Application half of the "While away" and "Mark reviewed" flows.
//!
//! The app owns the durable visit baseline and acknowledgement journal beside
//! the history, reusing the A6 [`DecisionBookmarks`] private sidecar for exact
//! reviewed exception keys and per-source last-seen cursors and the A7
//! [`agenturm_kernel::decision_delta`] pure comparison for every displayed
//! change summary. Nothing here reads raw payloads, starts capture, mutates the
//! observation archive or changes lifecycle/verification state. Opening Home
//! only reads state; it never acknowledges changes or advances a cursor.
//!
//! Deliberate acknowledgement rules:
//! - The UI sends the exact displayed scope together with the displayed A7
//!   baseline, history identity and snapshot. A reply that no longer matches
//!   the stored baseline, history identity, read incarnation or a read
//!   position that moved backwards is rejected as stale without writing.
//! - Only [`VisitAckScope::DisplayedChanges`] over a complete, untruncated
//!   displayed list advances the A7 baseline and A6 per-source cursors, and it
//!   commits the baseline of the *displayed* snapshot rather than reloading
//!   newer history. A concurrent arrival during acknowledgement therefore
//!   remains visibly pending instead of being suppressed.
//! - Group/entry acknowledgment records exact reviewed keys and history but
//!   never advances the cursor. Undo restores the previous A7 baseline and
//!   revokes only the exact keys added by that acknowledgment.
//! - Read-only and damaged review state fail closed for writes and show an
//!   explicit fallback while keeping the rest of Home usable.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use agenturm_kernel::decision_delta::{
    DecisionChangeGroup, DecisionCurrentState, DecisionCursor, DecisionCursorIdentity,
    DecisionCursorInput, DecisionCursorRevision, DecisionFactIdentity, DecisionRevision,
    RecoveryIdentity, VerificationGapIdentity, compute_decision_delta,
};
use agenturm_kernel::exception_candidates::{
    ExceptionCandidateId, ExceptionIdentityAnchor, ExceptionKind, ExceptionScope,
};
use agenturm_kernel::revision_verification::{RevisionEvidenceGap, RevisionVerdict};
use agenturm_kernel::verification_outcome::{CheckScopeKey, OutcomeScopeKey};
use agenturm_kernel::{ExtensionId, ReadSnapshot};
use agenturm_store::decision_bookmarks::{
    DecisionBookmarkError, DecisionBookmarkKey, DecisionBookmarks,
};
use agenturm_ui::decision_visits::{
    VisitAckScope, VisitActionRequest, VisitAvailability, VisitCounts, VisitDisplayedScope,
    VisitEntry, VisitGroupView, VisitReviewedRecord, VisitReviewedScope, VisitScopedEntry,
    VisitState, VisitStateIssue, VisitSubject, VisitUndoRequest,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const JOURNAL_VERSION: u32 = 1;
const MAX_VISIT_RECORDS: usize = 16;
const MAX_VISIT_KEYS_PER_RECORD: usize = 256;
const MAX_JOURNAL_BYTES: u64 = 8 * 1024 * 1024;
const PROBE_SOURCE: &str = "agenturm.visitprobe";
const JOURNAL_SUFFIX: &str = ".decision_visits.json";
const BOOKMARK_SUFFIX: &str = ".decision_bookmarks.sqlite";
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Safe owner display metadata keyed by exact owner identity. Providers never
/// need a branch here: callers populate labels from the existing catalog.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct VisitOwnerLabel {
    pub task: Option<String>,
    pub project: Option<String>,
    pub runtime: String,
    pub worker_name: Option<String>,
}

impl VisitOwnerLabel {
    pub(crate) fn new(
        task: Option<String>,
        project: Option<String>,
        runtime: impl Into<String>,
        worker_name: Option<String>,
    ) -> Self {
        Self {
            task,
            project,
            runtime: runtime.into(),
            worker_name,
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct VisitOwnerKey {
    source_id: String,
    session_id: Option<String>,
    worker_id: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct VisitCatalog {
    owners: BTreeMap<VisitOwnerKey, VisitOwnerLabel>,
    sources: BTreeMap<String, String>,
}

/// Project/runtime-derived fallback so a run without an admitted title keeps
/// a stable non-"Untitled task" label; the exact owner key still links it.
fn derived_visit_task(project: Option<&str>, runtime: &str) -> String {
    if let Some(project) = project
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.contains(['/', '\\']))
    {
        return format!("{project} run");
    }
    let runtime = runtime.trim();
    if !runtime.is_empty() && !runtime.eq_ignore_ascii_case("Unknown runtime") {
        return format!("{runtime} run");
    }
    "Recorded run".to_owned()
}

impl VisitCatalog {
    pub(crate) fn insert_source(
        &mut self,
        source_id: impl Into<String>,
        runtime: impl Into<String>,
    ) {
        self.sources.insert(source_id.into(), runtime.into());
    }

    pub(crate) fn insert_owner(
        &mut self,
        source_id: impl Into<String>,
        session_id: impl Into<String>,
        worker_id: Option<&str>,
        label: VisitOwnerLabel,
    ) {
        self.insert_owner_parts(source_id, Some(session_id.into()), worker_id, label);
    }

    pub(crate) fn insert_owner_parts(
        &mut self,
        source_id: impl Into<String>,
        session_id: Option<String>,
        worker_id: Option<&str>,
        label: VisitOwnerLabel,
    ) {
        self.owners.insert(
            VisitOwnerKey {
                source_id: source_id.into(),
                session_id,
                worker_id: worker_id.map(str::to_owned),
            },
            label,
        );
    }

    fn resolve_owner(
        &self,
        source_id: &ExtensionId,
        session_id: Option<&str>,
        worker_id: Option<&str>,
    ) -> (String, String) {
        let source_key = source_id.as_str().to_owned();
        let source_runtime = self
            .sources
            .get(&source_key)
            .cloned()
            .unwrap_or_else(|| "Unknown runtime".into());
        let worker_scope = worker_id.is_some();
        let exact_key = VisitOwnerKey {
            source_id: source_key.clone(),
            session_id: session_id.map(str::to_owned),
            worker_id: worker_id.map(str::to_owned),
        };
        let owner = self.owners.get(&exact_key).cloned().or_else(|| {
            if worker_scope {
                let session_key = VisitOwnerKey {
                    source_id: source_key.clone(),
                    session_id: session_id.map(str::to_owned),
                    worker_id: None,
                };
                self.owners.get(&session_key).cloned()
            } else {
                None
            }
        });
        let (task, project, runtime, worker_name) = match owner {
            Some(owner) => {
                let runtime = if owner.runtime.trim().is_empty() {
                    source_runtime
                } else {
                    owner.runtime
                };
                let task = owner
                    .task
                    .filter(|task| !task.trim().is_empty())
                    .unwrap_or_else(|| derived_visit_task(owner.project.as_deref(), &runtime));
                (task, owner.project, runtime, owner.worker_name)
            }
            None => {
                let task = match (session_id.is_some(), worker_scope) {
                    (true, true) => "Worker outside catalog",
                    (true, false) => "Session outside catalog",
                    (false, _) => "Source outside catalog",
                };
                (task.to_owned(), None, source_runtime, None)
            }
        };
        let mut owner_parts = Vec::new();
        if let Some(project) = project
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            owner_parts.push(project.to_owned());
        }
        if !runtime.trim().is_empty() {
            owner_parts.push(runtime);
        }
        if let Some(worker) = worker_name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            owner_parts.push(worker.to_owned());
        } else if worker_scope {
            owner_parts.push("Worker".into());
        }
        let owner = if owner_parts.is_empty() {
            "Unknown runtime".to_owned()
        } else {
            owner_parts.join(" · ")
        };
        (task, owner)
    }

    fn subject_for(
        &self,
        _group: DecisionChangeGroup,
        identity: &DecisionCursorIdentity,
    ) -> VisitSubject {
        let (source_id, session_id, worker_id) = match identity {
            DecisionCursorIdentity::NewWait(id) | DecisionCursorIdentity::Finish(id) => (
                &id.scope.source_id,
                id.scope.session_id.as_deref(),
                id.scope.worker_id.as_deref(),
            ),
            DecisionCursorIdentity::Recovery(identity) => (
                &identity.scope.source_id,
                Some(identity.scope.session_id.as_str()),
                identity.scope.worker_id.as_deref(),
            ),
            DecisionCursorIdentity::VerificationGap(identity) => (
                &identity.scope.source_id,
                Some(identity.scope.session_id.as_str()),
                identity.scope.worker_id.as_deref(),
            ),
        };
        let (task, owner) = self.resolve_owner(source_id, session_id, worker_id);
        let (reason, note) = match identity {
            DecisionCursorIdentity::NewWait(id) => (exception_kind_reason(id.kind, true), None),
            DecisionCursorIdentity::Finish(id) => (exception_kind_reason(id.kind, false), None),
            DecisionCursorIdentity::Recovery(_) => ("Recovered after a failure".into(), None),
            DecisionCursorIdentity::VerificationGap(identity) => (
                verdict_reason(identity.verdict).into(),
                identity.gap.map(gap_note).map(str::to_owned),
            ),
        };
        VisitSubject {
            task,
            owner,
            reason,
            note,
        }
    }
}

fn exception_kind_reason(kind: ExceptionKind, wait: bool) -> String {
    match kind {
        ExceptionKind::PendingRequest => {
            if wait {
                "Waiting for your response".into()
            } else {
                "Request still pending".into()
            }
        }
        ExceptionKind::AgentRunning => "Agent still working".into(),
        ExceptionKind::AgentCompleted => "Run finished".into(),
        ExceptionKind::AgentCompletedWithStaleCheck => "Finished · check is stale".into(),
        ExceptionKind::AgentFailed => "Run failed".into(),
        ExceptionKind::AgentInterrupted => "Run interrupted".into(),
        ExceptionKind::RecordedCheckFailed => "Recorded check failed".into(),
        ExceptionKind::RecordedToolFailed => "Recorded tool failed".into(),
        ExceptionKind::IncompleteSummaryCoverage | ExceptionKind::IncompleteCaptureCoverage => {
            "Coverage incomplete".into()
        }
    }
}

fn verdict_reason(verdict: RevisionVerdict) -> &'static str {
    match verdict {
        RevisionVerdict::PassedForRecordedRevision => "Needs verification · recorded pass",
        RevisionVerdict::PassedBeforeLaterChange => "Needs verification · changed after pass",
        RevisionVerdict::FailedForRecordedRevision => "Failed verification",
        RevisionVerdict::NoApplicableCheckRecorded => "No applicable check recorded",
        RevisionVerdict::RevisionOrCoverageUnknown => "Revision or coverage unknown",
    }
}

fn gap_note(gap: RevisionEvidenceGap) -> &'static str {
    match gap {
        RevisionEvidenceGap::NoRecordedCheck => "No recorded check",
        RevisionEvidenceGap::NoRecordedArtifactRevision => "No recorded artifact revision",
        RevisionEvidenceGap::SelectedArtifactRevisionNotExact => "Selected artifact is not exact",
        RevisionEvidenceGap::MissingExactLink => "Missing exact link",
        RevisionEvidenceGap::NonExactLink => "Non-exact link",
        RevisionEvidenceGap::ConflictingExactLinks => "Conflicting exact links",
        RevisionEvidenceGap::LinkedDifferentRevision => "Linked a different revision",
        RevisionEvidenceGap::LaterChangeAfterPass => "Later change after pass",
        RevisionEvidenceGap::OrderingUnknown => "Ordering unknown",
        RevisionEvidenceGap::ResultUnknown => "Result unknown",
        RevisionEvidenceGap::PartialOutcomeCoverage => "Partial outcome coverage",
        RevisionEvidenceGap::ArtifactLimitReached => "Artifact limit reached",
        RevisionEvidenceGap::LinkLimitReached => "Link limit reached",
        RevisionEvidenceGap::ContradictionLimitReached => "Contradiction limit reached",
        RevisionEvidenceGap::EvidenceReferenceLimitReached => "Evidence reference limit reached",
    }
}

/// Stale-scope reasons that reject a deliberate acknowledgment or undo.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VisitStaleReason {
    HistoryChanged,
    ReadIncarnationChanged,
    HistoryRegressed,
    BaselineChanged,
    ReviewOutdated,
}

impl VisitStaleReason {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::HistoryChanged => {
                "History changed since this view was shown · refresh before marking reviewed."
            }
            Self::ReadIncarnationChanged => {
                "History was restored or replaced since this view · refresh before marking reviewed."
            }
            Self::HistoryRegressed => {
                "History read position moved backwards · refresh before marking reviewed."
            }
            Self::BaselineChanged => {
                "Review state changed since this view · refresh before marking reviewed."
            }
            Self::ReviewOutdated => {
                "Another review changed the history since this view · refresh before undoing."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::enum_variant_names)] // Closed scope-rejection vocabulary.
pub(crate) enum VisitRejectReason {
    InvalidDisplayedScope,
    IncompleteDisplayedScope,
    EntryOutsideScope,
}

impl VisitRejectReason {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::InvalidDisplayedScope => {
                "Displayed review scope is invalid · refresh before marking reviewed."
            }
            Self::IncompleteDisplayedScope => {
                "Change list is partial or truncated · review individual items instead."
            }
            Self::EntryOutsideScope => {
                "Selected change is not part of the displayed scope · refresh first."
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum VisitAckOutcome {
    Applied {
        state: VisitState,
        reviewed: usize,
        newly_reviewed: usize,
        cursor_advanced: bool,
        baseline_initialized: bool,
        pending_after: usize,
    },
    Stale {
        state: VisitState,
        reason: VisitStaleReason,
    },
    Rejected {
        state: VisitState,
        reason: VisitRejectReason,
    },
    ReadOnly {
        state: VisitState,
    },
    Damaged {
        state: VisitState,
    },
    Unavailable {
        state: VisitState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum VisitUndoOutcome {
    Applied {
        state: VisitState,
        restored_baseline: bool,
    },
    Stale {
        state: VisitState,
        reason: VisitStaleReason,
    },
    NotFound {
        state: VisitState,
    },
    ReadOnly {
        state: VisitState,
    },
    Damaged {
        state: VisitState,
    },
    Unavailable {
        state: VisitState,
    },
}

/// Application service for durable visit baselines and reviewed history. It
/// wraps the A6 bookmark sidecar and stores only bounded exact-identity visit
/// metadata (never task labels, prompts, paths or payload text) in a private
/// sidecar journal beside the history.
pub(crate) struct DecisionVisits {
    history_path: PathBuf,
    journal_path: PathBuf,
    binding: [u8; 32],
    bookmarks: DecisionBookmarks,
    read_only: bool,
}

impl DecisionVisits {
    pub(crate) fn open(history_path: impl AsRef<Path>) -> Result<Self, String> {
        Self::open_inner(history_path.as_ref(), false)
    }

    #[allow(dead_code)] // Explicit read-only shell mode API retained for embedded callers.
    pub(crate) fn open_read_only(history_path: impl AsRef<Path>) -> Result<Self, String> {
        Self::open_inner(history_path.as_ref(), true)
    }

    fn open_inner(history_path: &Path, read_only: bool) -> Result<Self, String> {
        let history = history_path
            .canonicalize()
            .map_err(|error| format!("Open review state failed: {error}"))?;
        let binding = journal_binding(&history)
            .map_err(|error| format!("Open review state failed: {error}"))?;
        let bookmarks = DecisionBookmarks::open(&history)
            .map_err(|error| format!("Open review state failed: {error}"))?;
        let mut journal = history.as_os_str().to_owned();
        journal.push(JOURNAL_SUFFIX);
        Ok(Self {
            history_path: history,
            journal_path: PathBuf::from(journal),
            binding,
            bookmarks,
            read_only,
        })
    }

    fn bookmark_state_path(&self) -> PathBuf {
        let mut state = self.history_path.as_os_str().to_owned();
        state.push(BOOKMARK_SUFFIX);
        PathBuf::from(state)
    }

    /// Build the typed UI state. This is strictly read-only: it never creates
    /// the bookmark sidecar or visit journal, never acknowledges anything and
    /// never advances a cursor.
    pub(crate) fn state(
        &self,
        current: &DecisionCurrentState,
        catalog: &VisitCatalog,
    ) -> VisitState {
        let journal_read = self.read_journal();
        let mut availability = VisitAvailability::Ready;
        let journal = match journal_read {
            JournalRead::Missing => None,
            JournalRead::Valid(journal) => Some(journal),
            JournalRead::Damaged(reason) => {
                availability = VisitAvailability::Damaged { reason };
                None
            }
        };
        if let Err(reason) = self.probe_bookmarks()
            && !matches!(availability, VisitAvailability::Damaged { .. })
        {
            availability = VisitAvailability::Damaged { reason };
        }
        if availability.is_ready()
            && let Some(reason) = self.write_blocked()
        {
            availability = VisitAvailability::ReadOnly { reason };
        }

        let baseline_cursor = journal
            .as_ref()
            .and_then(|journal| journal.baseline.as_ref())
            .and_then(|baseline| baseline.to_decision_cursor().ok());
        let cursor_input = match baseline_cursor.clone() {
            Some(cursor) => DecisionCursorInput::Trusted(cursor),
            None => DecisionCursorInput::FirstVisit,
        };
        let delta = compute_decision_delta(cursor_input, current);

        let mut flat = Vec::new();
        for revision in &delta.new_waits.entries {
            flat.push(FlatEntry::from_decision(
                DecisionChangeGroup::NewWaits,
                DecisionCursorIdentity::NewWait(revision.identity.clone()),
                revision,
            ));
        }
        for revision in &delta.finishes.entries {
            flat.push(FlatEntry::from_decision(
                DecisionChangeGroup::Finishes,
                DecisionCursorIdentity::Finish(revision.identity.clone()),
                revision,
            ));
        }
        for revision in &delta.recoveries.entries {
            flat.push(FlatEntry::from_decision(
                DecisionChangeGroup::Recoveries,
                DecisionCursorIdentity::Recovery(revision.identity.clone()),
                revision,
            ));
        }
        for revision in &delta.verification_gaps.entries {
            flat.push(FlatEntry::from_decision(
                DecisionChangeGroup::VerificationGaps,
                DecisionCursorIdentity::VerificationGap(revision.identity.clone()),
                revision,
            ));
        }
        let keyed: Vec<Option<DecisionBookmarkKey>> = flat
            .iter()
            .map(|entry| bookmark_key_for(entry.group, &entry.identity, entry.revision))
            .collect();
        let keys: Vec<DecisionBookmarkKey> = keyed.iter().flatten().cloned().collect();
        let mut acknowledged = BTreeSet::new();
        if !keys.is_empty() && !matches!(availability, VisitAvailability::Damaged { .. }) {
            match self.bookmarks.acknowledged(&keys) {
                Ok(found) => acknowledged = found,
                Err(error) => {
                    availability = VisitAvailability::Damaged {
                        reason: bookmark_read_issue(&error),
                    };
                }
            }
        }

        let mut groups: BTreeMap<DecisionChangeGroup, VisitGroupView> = BTreeMap::new();
        let mut scoped_entries = Vec::with_capacity(flat.len());
        let counts = VisitCounts {
            new_waits: delta.new_waits.count,
            finishes: delta.finishes.count,
            recoveries: delta.recoveries.count,
            verification_gaps: delta.verification_gaps.count,
        };
        for group in [
            DecisionChangeGroup::NewWaits,
            DecisionChangeGroup::Finishes,
            DecisionChangeGroup::Recoveries,
            DecisionChangeGroup::VerificationGaps,
        ] {
            let group_entries: Vec<VisitEntry> = flat
                .iter()
                .zip(keyed.iter())
                .filter(|(entry, _)| entry.group == group)
                .map(|(entry, key)| {
                    let reviewed = key.as_ref().is_some_and(|key| acknowledged.contains(key));
                    scoped_entries.push(VisitScopedEntry {
                        group,
                        identity: entry.identity.clone(),
                        revision: entry.revision,
                    });
                    VisitEntry {
                        group,
                        identity: entry.identity.clone(),
                        revision: entry.revision,
                        stable_sequence: entry.stable_sequence,
                        observed_at_unix_ns: entry.observed_at_unix_ns,
                        subject: catalog.subject_for(group, &entry.identity),
                        reviewed,
                    }
                })
                .collect();
            let (count, truncated) = match group {
                DecisionChangeGroup::NewWaits => (delta.new_waits.count, delta.new_waits.truncated),
                DecisionChangeGroup::Finishes => (delta.finishes.count, delta.finishes.truncated),
                DecisionChangeGroup::Recoveries => {
                    (delta.recoveries.count, delta.recoveries.truncated)
                }
                DecisionChangeGroup::VerificationGaps => (
                    delta.verification_gaps.count,
                    delta.verification_gaps.truncated,
                ),
            };
            groups.insert(
                group,
                VisitGroupView {
                    group,
                    count,
                    entries: group_entries,
                    truncated,
                },
            );
        }

        let coverage_complete = !matches!(
            delta.coverage.status,
            agenturm_kernel::decision_delta::DecisionDeltaStatus::InvalidCurrentView
        ) && !delta.coverage.page_truncated
            && !delta.coverage.collection_truncated
            && !delta.coverage.entries_truncated
            && !delta.coverage.cursor_revisions_truncated
            && delta.coverage.ignored_revisions == 0;
        let displayed = VisitDisplayedScope {
            history_identity: current.history_identity.clone(),
            snapshot_id: current.snapshot_id,
            baseline: baseline_cursor,
            entries: scoped_entries,
            next_cursor: delta.next_cursor.clone(),
            coverage_complete,
            counts,
            entries_truncated: delta.coverage.entries_truncated
                || delta.coverage.cursor_revisions_truncated,
        };

        let mut reviewed_history = Vec::new();
        if let Some(journal) = journal.as_ref() {
            let latest_active = journal
                .records
                .iter()
                .filter(|record| record.undone_at_unix_ns.is_none())
                .map(|record| record.id)
                .max();
            for record in journal.records.iter().rev() {
                let undone = record.undone_at_unix_ns.is_some();
                reviewed_history.push(VisitReviewedRecord {
                    id: record.id,
                    acknowledged_at_unix_ns: Some(record.acknowledged_at_unix_ns),
                    scope: match record.scope {
                        StoredReviewScope::DisplayedChanges => VisitReviewedScope::DisplayedChanges,
                        StoredReviewScope::Group { group } => {
                            VisitReviewedScope::Group(group.into())
                        }
                        StoredReviewScope::Entry { group } => {
                            VisitReviewedScope::Entry(group.into())
                        }
                    },
                    counts: VisitCounts {
                        new_waits: record.counts.new_waits,
                        finishes: record.counts.finishes,
                        recoveries: record.counts.recoveries,
                        verification_gaps: record.counts.verification_gaps,
                    },
                    entry_count: record.entry_count,
                    undone,
                    can_undo: availability.is_ready()
                        && !undone
                        && latest_active == Some(record.id),
                });
            }
        }

        VisitState::new(
            availability,
            delta.coverage,
            counts,
            groups,
            reviewed_history,
            displayed,
        )
    }

    pub(crate) fn acknowledge(
        &self,
        request: &VisitActionRequest,
        current: &DecisionCurrentState,
        catalog: &VisitCatalog,
    ) -> VisitAckOutcome {
        let base = self.state(current, catalog);
        if !base.availability.is_ready() {
            return ack_unavailable(base);
        }
        if self.read_only {
            let mut state = base;
            state.set_notice(VisitStateIssue::ReadOnlyMode.sentence());
            return VisitAckOutcome::ReadOnly { state };
        }
        let mut journal = match self.read_journal() {
            JournalRead::Missing => empty_journal(self.binding),
            JournalRead::Valid(journal) => journal,
            JournalRead::Damaged(reason) => {
                let mut state = base;
                state.set_notice(reason.sentence());
                return VisitAckOutcome::Damaged { state };
            }
        };
        if let Err(reason) = self.validate_ack_scope(request, current, &journal) {
            let mut state = base;
            state.set_notice(reason.message());
            return VisitAckOutcome::Stale { state, reason };
        }
        let scope_entries = match self.scope_entries(request) {
            Ok(entries) => entries,
            Err(reason) => {
                let mut state = base;
                state.set_notice(reason.message());
                return VisitAckOutcome::Rejected { state, reason };
            }
        };
        let is_displayed = matches!(request.scope, VisitAckScope::DisplayedChanges);
        let displayed_cursor = if is_displayed {
            let Some(cursor) = request.displayed.next_cursor.clone() else {
                let mut state = base;
                state.set_notice(VisitRejectReason::InvalidDisplayedScope.message());
                return VisitAckOutcome::Rejected {
                    state,
                    reason: VisitRejectReason::InvalidDisplayedScope,
                };
            };
            if cursor.validate().is_err()
                || cursor.history_identity != request.displayed.history_identity
                || cursor.snapshot_id != request.displayed.snapshot_id
                || cursor.sequence != request.displayed.snapshot_id.watermark()
            {
                let mut state = base;
                state.set_notice(VisitRejectReason::InvalidDisplayedScope.message());
                return VisitAckOutcome::Rejected {
                    state,
                    reason: VisitRejectReason::InvalidDisplayedScope,
                };
            }
            Some(cursor)
        } else {
            None
        };
        let keys: Vec<DecisionBookmarkKey> = scope_entries
            .iter()
            .filter_map(|entry| bookmark_key_for(entry.group, &entry.identity, entry.revision))
            .collect();
        if keys.len() != scope_entries.len() {
            let mut state = base;
            state.set_notice(
                "Selected change identity could not be recorded · nothing was marked reviewed.",
            );
            return VisitAckOutcome::Rejected {
                state,
                reason: VisitRejectReason::InvalidDisplayedScope,
            };
        }
        let existing = match self.bookmarks.acknowledged(&keys) {
            Ok(found) => found,
            Err(error) => {
                let mut state = base;
                state.set_notice(bookmark_write_issue(&error).sentence());
                return if matches!(
                    bookmark_write_issue(&error),
                    VisitStateIssue::FilePermissions | VisitStateIssue::ReadOnlyMode
                ) {
                    VisitAckOutcome::ReadOnly { state }
                } else {
                    VisitAckOutcome::Damaged { state }
                };
            }
        };
        let new_keys: Vec<DecisionBookmarkKey> = keys
            .into_iter()
            .filter(|key| !existing.contains(key))
            .collect();
        let new_baseline = if let Some(cursor) = displayed_cursor.clone() {
            Some(StoredCursor::from_cursor(&cursor))
        } else {
            journal.baseline.clone()
        };
        let changed_baseline = is_displayed && new_baseline != journal.baseline;
        let baseline_initialized = is_displayed && changed_baseline && journal.baseline.is_none();
        if !changed_baseline && new_keys.is_empty() {
            let mut state = base;
            state.set_notice(if is_displayed && journal.baseline.is_none() {
                "Started tracking changes from this visit."
            } else {
                "No new changes to mark reviewed."
            });
            return VisitAckOutcome::Applied {
                state,
                reviewed: scope_entries.len(),
                newly_reviewed: 0,
                cursor_advanced: false,
                baseline_initialized,
                pending_after: 0,
            };
        }
        if let Some(reason) = self.write_blocked() {
            let mut state = base;
            state.set_notice(reason.sentence());
            return match reason {
                VisitStateIssue::ReadOnlyMode
                | VisitStateIssue::FilePermissions
                | VisitStateIssue::PermissionDenied => VisitAckOutcome::ReadOnly { state },
                _ => VisitAckOutcome::Damaged { state },
            };
        }
        let Some(now) = now_unix_ns() else {
            let mut state = base;
            state
                .set_notice("Review state could not be timestamped · nothing was marked reviewed.");
            return VisitAckOutcome::Unavailable { state };
        };
        let record_id = journal
            .records
            .iter()
            .map(|record| record.id)
            .max()
            .unwrap_or(0)
            .max(journal.next_record_id.saturating_sub(1))
            + 1;
        let scope_counts = match &request.scope {
            VisitAckScope::DisplayedChanges => request.displayed.counts,
            VisitAckScope::Group(group) => {
                let mut counts = VisitCounts::default();
                match group {
                    DecisionChangeGroup::NewWaits => counts.new_waits = scope_entries.len(),
                    DecisionChangeGroup::Finishes => counts.finishes = scope_entries.len(),
                    DecisionChangeGroup::Recoveries => counts.recoveries = scope_entries.len(),
                    DecisionChangeGroup::VerificationGaps => {
                        counts.verification_gaps = scope_entries.len()
                    }
                }
                counts
            }
            VisitAckScope::Entry { group, .. } => {
                let mut counts = VisitCounts::default();
                match group {
                    DecisionChangeGroup::NewWaits => counts.new_waits = 1,
                    DecisionChangeGroup::Finishes => counts.finishes = 1,
                    DecisionChangeGroup::Recoveries => counts.recoveries = 1,
                    DecisionChangeGroup::VerificationGaps => counts.verification_gaps = 1,
                }
                counts
            }
        };
        let stored_scope = match &request.scope {
            VisitAckScope::DisplayedChanges => StoredReviewScope::DisplayedChanges,
            VisitAckScope::Group(group) => StoredReviewScope::Group {
                group: StoredGroup::from(*group),
            },
            VisitAckScope::Entry { group, .. } => StoredReviewScope::Entry {
                group: StoredGroup::from(*group),
            },
        };
        let record = StoredReviewRecord {
            id: record_id,
            acknowledged_at_unix_ns: now,
            scope: stored_scope,
            counts: StoredCounts {
                new_waits: scope_counts.new_waits,
                finishes: scope_counts.finishes,
                recoveries: scope_counts.recoveries,
                verification_gaps: scope_counts.verification_gaps,
            },
            entry_count: scope_entries.len(),
            keys: new_keys.iter().map(StoredBookmarkKey::from).collect(),
            changed_baseline,
            previous_baseline: if changed_baseline {
                journal.baseline.clone()
            } else {
                None
            },
            undone_at_unix_ns: None,
        };
        journal.baseline = new_baseline;
        journal.records.push(record);
        journal.next_record_id = record_id + 1;
        while journal.records.len() > MAX_VISIT_RECORDS {
            journal.records.remove(0);
        }
        let staged = match self.stage_journal(&journal) {
            Ok(staged) => staged,
            Err(reason) => {
                let mut state = base;
                state.set_notice(reason.sentence());
                return match reason {
                    VisitStateIssue::ReadOnlyMode
                    | VisitStateIssue::FilePermissions
                    | VisitStateIssue::PermissionDenied => VisitAckOutcome::ReadOnly { state },
                    _ => VisitAckOutcome::Damaged { state },
                };
            }
        };
        for key in &new_keys {
            if let Err(error) = self.bookmarks.acknowledge(key) {
                let reason = bookmark_write_issue(&error);
                staged.discard();
                let mut state = base;
                state.set_notice(reason.sentence());
                return match reason {
                    VisitStateIssue::ReadOnlyMode
                    | VisitStateIssue::FilePermissions
                    | VisitStateIssue::PermissionDenied => VisitAckOutcome::ReadOnly { state },
                    _ => VisitAckOutcome::Damaged { state },
                };
            }
        }
        if let Some(cursor) = displayed_cursor.as_ref() {
            let mut sources = BTreeSet::new();
            for revision in &cursor.revisions {
                sources.insert(identity_source(&revision.identity).clone());
            }
            for source in sources {
                if let Err(error) = self.bookmarks.advance_last_seen(&source, cursor.sequence) {
                    let reason = bookmark_write_issue(&error);
                    staged.discard();
                    let mut state = base;
                    state.set_notice(reason.sentence());
                    return match reason {
                        VisitStateIssue::ReadOnlyMode
                        | VisitStateIssue::FilePermissions
                        | VisitStateIssue::PermissionDenied => VisitAckOutcome::ReadOnly { state },
                        _ => VisitAckOutcome::Damaged { state },
                    };
                }
            }
        }
        if let Err(reason) = self.commit_journal(staged) {
            let mut state = base;
            state.set_notice(reason.sentence());
            return match reason {
                VisitStateIssue::ReadOnlyMode
                | VisitStateIssue::FilePermissions
                | VisitStateIssue::PermissionDenied => VisitAckOutcome::ReadOnly { state },
                _ => VisitAckOutcome::Unavailable { state },
            };
        }
        let mut state = self.state(current, catalog);
        let pending_after = state.counts.total();
        let notice = if is_displayed {
            let mut text = if scope_entries.is_empty() {
                "Started tracking changes from this visit.".to_owned()
            } else if new_keys.is_empty() {
                "Review baseline updated · Undo available".to_owned()
            } else {
                format!(
                    "Reviewed {} displayed change(s) · Undo available",
                    scope_entries.len()
                )
            };
            if pending_after > 0 {
                write!(
                    &mut text,
                    " · {pending_after} new change(s) arrived and stay pending"
                )
                .expect("write to string");
            }
            text
        } else if new_keys.is_empty() {
            "No new changes to mark reviewed.".to_owned()
        } else {
            format!(
                "Reviewed {} change(s) · Undo available",
                scope_entries.len()
            )
        };
        state.set_notice(notice);
        VisitAckOutcome::Applied {
            state,
            reviewed: scope_entries.len(),
            newly_reviewed: new_keys.len(),
            cursor_advanced: changed_baseline,
            baseline_initialized,
            pending_after,
        }
    }

    fn validate_ack_scope(
        &self,
        request: &VisitActionRequest,
        current: &DecisionCurrentState,
        journal: &JournalFile,
    ) -> Result<(), VisitStaleReason> {
        if request.displayed.history_identity != current.history_identity {
            return Err(VisitStaleReason::HistoryChanged);
        }
        if request.displayed.snapshot_id.incarnation() != current.snapshot_id.incarnation() {
            return Err(VisitStaleReason::ReadIncarnationChanged);
        }
        if current.snapshot_id.watermark() < request.displayed.snapshot_id.watermark() {
            return Err(VisitStaleReason::HistoryRegressed);
        }
        let baseline = journal
            .baseline
            .as_ref()
            .map(StoredCursor::to_decision_cursor)
            .transpose()
            .map_err(|_| VisitStaleReason::BaselineChanged)?;
        if baseline != request.displayed.baseline {
            return Err(VisitStaleReason::BaselineChanged);
        }
        Ok(())
    }

    fn scope_entries(
        &self,
        request: &VisitActionRequest,
    ) -> Result<Vec<VisitScopedEntry>, VisitRejectReason> {
        let displayed = &request.displayed;
        let mut seen = BTreeSet::new();
        for entry in &displayed.entries {
            if !seen.insert((entry.group, entry.identity.clone())) {
                return Err(VisitRejectReason::InvalidDisplayedScope);
            }
        }
        match &request.scope {
            VisitAckScope::DisplayedChanges => {
                if !displayed.coverage_complete
                    || displayed.entries_truncated
                    || displayed.counts.total() != displayed.entries.len()
                {
                    return Err(VisitRejectReason::IncompleteDisplayedScope);
                }
                let Some(cursor) = displayed.next_cursor.as_ref() else {
                    return Err(VisitRejectReason::InvalidDisplayedScope);
                };
                if cursor.validate().is_err()
                    || cursor.history_identity != displayed.history_identity
                    || cursor.snapshot_id != displayed.snapshot_id
                    || cursor.sequence != displayed.snapshot_id.watermark()
                {
                    return Err(VisitRejectReason::InvalidDisplayedScope);
                }
                Ok(displayed.entries.clone())
            }
            VisitAckScope::Group(group) => {
                let entries: Vec<VisitScopedEntry> = displayed
                    .entries
                    .iter()
                    .filter(|entry| entry.group == *group)
                    .cloned()
                    .collect();
                if entries.is_empty() {
                    return Err(VisitRejectReason::EntryOutsideScope);
                }
                Ok(entries)
            }
            VisitAckScope::Entry {
                group,
                identity,
                revision,
            } => {
                let found = displayed.entries.iter().find(|entry| {
                    entry.group == *group
                        && &entry.identity == identity
                        && entry.revision == *revision
                });
                match found {
                    Some(entry) => Ok(vec![entry.clone()]),
                    None => Err(VisitRejectReason::EntryOutsideScope),
                }
            }
        }
    }

    pub(crate) fn undo(
        &self,
        request: &VisitUndoRequest,
        current: &DecisionCurrentState,
        catalog: &VisitCatalog,
    ) -> VisitUndoOutcome {
        let base = self.state(current, catalog);
        if !base.availability.is_ready() {
            return undo_unavailable(base);
        }
        if self.read_only {
            let mut state = base;
            state.set_notice(VisitStateIssue::ReadOnlyMode.sentence());
            return VisitUndoOutcome::ReadOnly { state };
        }
        let mut journal = match self.read_journal() {
            JournalRead::Missing => {
                let mut state = base;
                state.set_notice("No reviewed history to undo.");
                return VisitUndoOutcome::NotFound { state };
            }
            JournalRead::Valid(journal) => journal,
            JournalRead::Damaged(reason) => {
                let mut state = base;
                state.set_notice(reason.sentence());
                return VisitUndoOutcome::Damaged { state };
            }
        };
        if request.history_identity != current.history_identity {
            let mut state = base;
            let reason = VisitStaleReason::HistoryChanged;
            state.set_notice(reason.message());
            return VisitUndoOutcome::Stale { state, reason };
        }
        let baseline = match journal
            .baseline
            .as_ref()
            .map(StoredCursor::to_decision_cursor)
            .transpose()
        {
            Ok(baseline) => baseline,
            Err(()) => {
                let mut state = base;
                state.set_notice(VisitStateIssue::CorruptState.sentence());
                return VisitUndoOutcome::Damaged { state };
            }
        };
        if baseline != request.expected_baseline {
            let mut state = base;
            let reason = VisitStaleReason::BaselineChanged;
            state.set_notice(reason.message());
            return VisitUndoOutcome::Stale { state, reason };
        }
        let latest_active = journal
            .records
            .iter()
            .filter(|record| record.undone_at_unix_ns.is_none())
            .map(|record| record.id)
            .max();
        let record_index = journal.records.iter().position(|record| {
            record.id == request.record_id && record.undone_at_unix_ns.is_none()
        });
        let Some(record_index) = record_index else {
            let mut state = base;
            state.set_notice("That reviewed record is already undone or unavailable.");
            return VisitUndoOutcome::NotFound { state };
        };
        if latest_active != Some(request.record_id) {
            let mut state = base;
            let reason = VisitStaleReason::ReviewOutdated;
            state.set_notice(reason.message());
            return VisitUndoOutcome::Stale { state, reason };
        }
        if let Some(reason) = self.write_blocked() {
            let mut state = base;
            state.set_notice(reason.sentence());
            return match reason {
                VisitStateIssue::ReadOnlyMode
                | VisitStateIssue::FilePermissions
                | VisitStateIssue::PermissionDenied => VisitUndoOutcome::ReadOnly { state },
                _ => VisitUndoOutcome::Damaged { state },
            };
        }
        let Some(now) = now_unix_ns() else {
            let mut state = base;
            state.set_notice("Review state could not be timestamped · undo was not applied.");
            return VisitUndoOutcome::Unavailable { state };
        };
        let record_keys: Vec<DecisionBookmarkKey> = journal.records[record_index]
            .keys
            .iter()
            .map(StoredBookmarkKey::to_key)
            .collect::<Result<Vec<_>, _>>()
            .unwrap_or_default();
        if record_keys.len() != journal.records[record_index].keys.len() {
            let mut state = base;
            state.set_notice(VisitStateIssue::CorruptState.sentence());
            return VisitUndoOutcome::Damaged { state };
        }
        let mut referenced_by_other = BTreeSet::new();
        for (index, record) in journal.records.iter().enumerate() {
            if index == record_index || record.undone_at_unix_ns.is_some() {
                continue;
            }
            for key in &record.keys {
                if let Ok(key) = key.to_key() {
                    referenced_by_other.insert(key);
                }
            }
        }
        let keys_to_revoke: Vec<DecisionBookmarkKey> = record_keys
            .into_iter()
            .filter(|key| !referenced_by_other.contains(key))
            .collect();
        let restored_baseline = journal.records[record_index].changed_baseline;
        journal.records[record_index].undone_at_unix_ns = Some(now);
        if restored_baseline {
            journal.baseline = journal.records[record_index].previous_baseline.clone();
        }
        let staged = match self.stage_journal(&journal) {
            Ok(staged) => staged,
            Err(reason) => {
                let mut state = base;
                state.set_notice(reason.sentence());
                return match reason {
                    VisitStateIssue::ReadOnlyMode
                    | VisitStateIssue::FilePermissions
                    | VisitStateIssue::PermissionDenied => VisitUndoOutcome::ReadOnly { state },
                    _ => VisitUndoOutcome::Unavailable { state },
                };
            }
        };
        for key in &keys_to_revoke {
            if let Err(error) = self.bookmarks.revoke(key) {
                let reason = bookmark_write_issue(&error);
                staged.discard();
                let mut state = base;
                state.set_notice(reason.sentence());
                return match reason {
                    VisitStateIssue::ReadOnlyMode
                    | VisitStateIssue::FilePermissions
                    | VisitStateIssue::PermissionDenied => VisitUndoOutcome::ReadOnly { state },
                    _ => VisitUndoOutcome::Damaged { state },
                };
            }
        }
        if let Err(reason) = self.commit_journal(staged) {
            let mut state = base;
            state.set_notice(reason.sentence());
            return VisitUndoOutcome::Unavailable { state };
        }
        let mut state = self.state(current, catalog);
        state.set_notice(if restored_baseline {
            "Review undone · changes while away restored."
        } else {
            "Review undone · item is no longer marked reviewed."
        });
        VisitUndoOutcome::Applied {
            state,
            restored_baseline,
        }
    }

    fn probe_bookmarks(&self) -> Result<(), VisitStateIssue> {
        let source = ExtensionId::parse(PROBE_SOURCE).expect("fixed probe source is valid");
        let key = DecisionBookmarkKey::new(source, "visit-probe", None, "probe", "probe", 0)
            .expect("fixed probe key is valid");
        self.bookmarks
            .acknowledged(&[key])
            .map(|_| ())
            .map_err(|error| bookmark_read_issue(&error))
    }

    fn write_blocked(&self) -> Option<VisitStateIssue> {
        if self.read_only {
            return Some(VisitStateIssue::ReadOnlyMode);
        }
        if !path_writable(&self.journal_path) {
            return Some(VisitStateIssue::FilePermissions);
        }
        if !path_writable(&self.bookmark_state_path()) {
            return Some(VisitStateIssue::FilePermissions);
        }
        None
    }

    fn read_journal(&self) -> JournalRead {
        let actual_binding = match journal_binding(&self.history_path) {
            Ok(binding) => binding,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return JournalRead::Damaged(VisitStateIssue::PermissionDenied);
            }
            Err(_) => return JournalRead::Damaged(VisitStateIssue::Unavailable),
        };
        if actual_binding != self.binding {
            return JournalRead::Damaged(VisitStateIssue::HistoryChanged);
        }
        let metadata = match fs::symlink_metadata(&self.journal_path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return JournalRead::Damaged(VisitStateIssue::CorruptState),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return JournalRead::Missing,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return JournalRead::Damaged(VisitStateIssue::PermissionDenied);
            }
            Err(_) => return JournalRead::Damaged(VisitStateIssue::Unavailable),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
                return JournalRead::Damaged(VisitStateIssue::CorruptState);
            }
        }
        #[cfg(not(unix))]
        let _ = &metadata;
        if metadata.len() > MAX_JOURNAL_BYTES {
            return JournalRead::Damaged(VisitStateIssue::CorruptState);
        }
        let bytes = match fs::read(&self.journal_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return JournalRead::Damaged(VisitStateIssue::PermissionDenied);
            }
            Err(_) => return JournalRead::Damaged(VisitStateIssue::Unavailable),
        };
        let journal: JournalFile = match serde_json::from_slice(&bytes) {
            Ok(journal) => journal,
            Err(_) => return JournalRead::Damaged(VisitStateIssue::CorruptState),
        };
        if journal.version != JOURNAL_VERSION
            || journal.history_binding != hex_digest(&self.binding)
            || validate_journal(&journal).is_err()
        {
            if journal.version == JOURNAL_VERSION
                && journal.history_binding != hex_digest(&self.binding)
            {
                return JournalRead::Damaged(VisitStateIssue::HistoryChanged);
            }
            return JournalRead::Damaged(VisitStateIssue::CorruptState);
        }
        JournalRead::Valid(journal)
    }

    fn stage_journal(&self, journal: &JournalFile) -> Result<StagedJournal, VisitStateIssue> {
        let bytes = serde_json::to_vec(journal).map_err(|_| VisitStateIssue::Unavailable)?;
        if bytes.len() as u64 > MAX_JOURNAL_BYTES {
            return Err(VisitStateIssue::Unavailable);
        }
        let parent = self
            .journal_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let file_name = self
            .journal_path
            .file_name()
            .map(|name| name.to_owned())
            .unwrap_or_else(|| std::ffi::OsString::from("decision_visits"));
        for _ in 0..8 {
            let mut temp_name = file_name.clone();
            let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let mut extra =
                std::ffi::OsString::from(format!(".tmp.{}.{}", std::process::id(), sequence));
            temp_name.push(&extra);
            extra.clear();
            let temp_path = parent.join(&temp_name);
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&temp_path) {
                Ok(mut file) => {
                    if let Err(error) = file.write_all(&bytes).and_then(|_| file.sync_all()) {
                        let _ = fs::remove_file(&temp_path);
                        return Err(write_io_issue(&error));
                    }
                    return Ok(StagedJournal { temp_path });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(write_io_issue(&error)),
            }
        }
        Err(VisitStateIssue::Unavailable)
    }

    fn commit_journal(&self, staged: StagedJournal) -> Result<(), VisitStateIssue> {
        if let Err(error) = fs::rename(&staged.temp_path, &self.journal_path) {
            let _ = fs::remove_file(&staged.temp_path);
            return Err(write_io_issue(&error));
        }
        Ok(())
    }
}

struct FlatEntry {
    group: DecisionChangeGroup,
    identity: DecisionCursorIdentity,
    revision: u64,
    stable_sequence: u64,
    observed_at_unix_ns: Option<u64>,
}

impl FlatEntry {
    fn from_decision<T>(
        group: DecisionChangeGroup,
        identity: DecisionCursorIdentity,
        revision: &DecisionRevision<T>,
    ) -> Self {
        Self {
            group,
            identity,
            revision: revision.revision,
            stable_sequence: revision.stable_sequence,
            observed_at_unix_ns: revision.observed_at_unix_ns,
        }
    }
}

struct StagedJournal {
    temp_path: PathBuf,
}

impl StagedJournal {
    fn discard(self) {
        let _ = fs::remove_file(self.temp_path);
    }
}

enum JournalRead {
    Missing,
    Valid(JournalFile),
    Damaged(VisitStateIssue),
}

fn ack_unavailable(state: VisitState) -> VisitAckOutcome {
    match state.availability {
        VisitAvailability::ReadOnly { .. } => VisitAckOutcome::ReadOnly { state },
        VisitAvailability::Damaged { .. } => VisitAckOutcome::Damaged { state },
        VisitAvailability::Loading | VisitAvailability::Ready => {
            VisitAckOutcome::Unavailable { state }
        }
    }
}

fn undo_unavailable(state: VisitState) -> VisitUndoOutcome {
    match state.availability {
        VisitAvailability::ReadOnly { .. } => VisitUndoOutcome::ReadOnly { state },
        VisitAvailability::Damaged { .. } => VisitUndoOutcome::Damaged { state },
        VisitAvailability::Loading | VisitAvailability::Ready => {
            VisitUndoOutcome::Unavailable { state }
        }
    }
}

fn bookmark_read_issue(error: &DecisionBookmarkError) -> VisitStateIssue {
    match error {
        DecisionBookmarkError::HistoryChanged => VisitStateIssue::HistoryChanged,
        DecisionBookmarkError::UnrecognizedState
        | DecisionBookmarkError::Sqlite(_)
        | DecisionBookmarkError::Invalid(_) => VisitStateIssue::CorruptState,
        DecisionBookmarkError::ReadOnly => VisitStateIssue::FilePermissions,
        DecisionBookmarkError::Io(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            VisitStateIssue::PermissionDenied
        }
        DecisionBookmarkError::Io(_) => VisitStateIssue::Unavailable,
    }
}

fn bookmark_write_issue(error: &DecisionBookmarkError) -> VisitStateIssue {
    match error {
        DecisionBookmarkError::ReadOnly => VisitStateIssue::FilePermissions,
        DecisionBookmarkError::Io(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            VisitStateIssue::FilePermissions
        }
        _ => bookmark_read_issue(error),
    }
}

fn write_io_issue(error: &io::Error) -> VisitStateIssue {
    match error.kind() {
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
            VisitStateIssue::FilePermissions
        }
        _ => VisitStateIssue::Unavailable,
    }
}

fn empty_journal(binding: [u8; 32]) -> JournalFile {
    JournalFile {
        version: JOURNAL_VERSION,
        history_binding: hex_digest(&binding),
        baseline: None,
        records: Vec::new(),
        next_record_id: 1,
    }
}

fn now_unix_ns() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
        .filter(|now| *now > 0 && *now <= i64::MAX as u64)
}

fn path_writable(path: &Path) -> bool {
    let check = |metadata: &fs::Metadata| -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            metadata.mode() & 0o200 != 0
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            true
        }
    };
    match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.is_file() && check(&metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().unwrap_or(Path::new("."));
            match fs::metadata(parent) {
                Ok(metadata) => metadata.is_dir() && check(&metadata),
                Err(_) => false,
            }
        }
        Err(_) => false,
    }
}

fn validate_journal(journal: &JournalFile) -> Result<(), ()> {
    if journal.version != JOURNAL_VERSION
        || journal.records.len() > MAX_VISIT_RECORDS
        || journal.next_record_id == 0
    {
        return Err(());
    }
    if let Some(baseline) = journal.baseline.as_ref() {
        baseline.to_decision_cursor()?;
    }
    let mut last_id = 0u64;
    for record in &journal.records {
        if record.id <= last_id
            || record.id >= journal.next_record_id
            || record.acknowledged_at_unix_ns == 0
            || record.keys.len() > MAX_VISIT_KEYS_PER_RECORD
        {
            return Err(());
        }
        last_id = record.id;
        for key in &record.keys {
            key.to_key()?;
        }
        if record.changed_baseline {
            if let Some(previous) = record.previous_baseline.as_ref() {
                previous.to_decision_cursor()?;
            }
        } else if record.previous_baseline.is_some() {
            return Err(());
        }
    }
    Ok(())
}

fn journal_binding(path: &Path) -> io::Result<[u8; 32]> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "decision visits history must be a regular file",
        ));
    }
    let mut hash = Sha256::new();
    hash.update(b"agenturm-decision-visits-history-v1");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.update(metadata.dev().to_be_bytes());
        hash.update(metadata.ino().to_be_bytes());
    }
    match metadata.created() {
        Ok(created) => {
            let elapsed = created.duration_since(UNIX_EPOCH).unwrap_or_default();
            hash.update(elapsed.as_nanos().to_be_bytes());
        }
        #[cfg(unix)]
        Err(_) => {}
        #[cfg(not(unix))]
        Err(error) => return Err(error),
    }
    Ok(hash.finalize().into())
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut text, "{byte:02x}").expect("write hex digest");
    }
    text
}

fn identity_source(identity: &DecisionCursorIdentity) -> &ExtensionId {
    match identity {
        DecisionCursorIdentity::NewWait(id) | DecisionCursorIdentity::Finish(id) => {
            &id.scope.source_id
        }
        DecisionCursorIdentity::Recovery(identity) => &identity.scope.source_id,
        DecisionCursorIdentity::VerificationGap(identity) => &identity.scope.source_id,
    }
}

fn bookmark_key_for(
    group: DecisionChangeGroup,
    identity: &DecisionCursorIdentity,
    revision: u64,
) -> Option<DecisionBookmarkKey> {
    let stored = StoredIdentity::from_identity(identity);
    let canonical = serde_json::to_string(&stored).ok()?;
    let mut hash = Sha256::new();
    hash.update(b"agenturm-decision-visit-key-v1");
    hash.update([0u8]);
    hash.update(canonical.as_bytes());
    let anchor = hex_digest(&hash.finalize());
    let kind = format!("visit.{}", group_token(group));
    let (source_id, session_id, worker_id) = identity_scope(identity);
    let session = session_id
        .map(str::to_owned)
        .unwrap_or_else(|| "source-scope".to_owned());
    DecisionBookmarkKey::new(
        source_id.clone(),
        session,
        worker_id.map(str::to_owned),
        kind,
        anchor,
        revision,
    )
    .ok()
}

fn identity_scope(identity: &DecisionCursorIdentity) -> (&ExtensionId, Option<&str>, Option<&str>) {
    match identity {
        DecisionCursorIdentity::NewWait(id) | DecisionCursorIdentity::Finish(id) => (
            &id.scope.source_id,
            id.scope.session_id.as_deref(),
            id.scope.worker_id.as_deref(),
        ),
        DecisionCursorIdentity::Recovery(identity) => (
            &identity.scope.source_id,
            Some(identity.scope.session_id.as_str()),
            identity.scope.worker_id.as_deref(),
        ),
        DecisionCursorIdentity::VerificationGap(identity) => (
            &identity.scope.source_id,
            Some(identity.scope.session_id.as_str()),
            identity.scope.worker_id.as_deref(),
        ),
    }
}

fn group_token(group: DecisionChangeGroup) -> &'static str {
    match group {
        DecisionChangeGroup::NewWaits => "new_waits",
        DecisionChangeGroup::Finishes => "finishes",
        DecisionChangeGroup::Recoveries => "recoveries",
        DecisionChangeGroup::VerificationGaps => "verification_gaps",
    }
}

fn exception_kind_token(kind: ExceptionKind) -> &'static str {
    match kind {
        ExceptionKind::PendingRequest => "pending_request",
        ExceptionKind::AgentRunning => "agent_running",
        ExceptionKind::AgentCompleted => "agent_completed",
        ExceptionKind::AgentCompletedWithStaleCheck => "agent_completed_with_stale_check",
        ExceptionKind::AgentFailed => "agent_failed",
        ExceptionKind::AgentInterrupted => "agent_interrupted",
        ExceptionKind::RecordedCheckFailed => "recorded_check_failed",
        ExceptionKind::RecordedToolFailed => "recorded_tool_failed",
        ExceptionKind::IncompleteSummaryCoverage => "incomplete_summary_coverage",
        ExceptionKind::IncompleteCaptureCoverage => "incomplete_capture_coverage",
    }
}

fn parse_exception_kind(value: &str) -> Option<ExceptionKind> {
    Some(match value {
        "pending_request" => ExceptionKind::PendingRequest,
        "agent_running" => ExceptionKind::AgentRunning,
        "agent_completed" => ExceptionKind::AgentCompleted,
        "agent_completed_with_stale_check" => ExceptionKind::AgentCompletedWithStaleCheck,
        "agent_failed" => ExceptionKind::AgentFailed,
        "agent_interrupted" => ExceptionKind::AgentInterrupted,
        "recorded_check_failed" => ExceptionKind::RecordedCheckFailed,
        "recorded_tool_failed" => ExceptionKind::RecordedToolFailed,
        "incomplete_summary_coverage" => ExceptionKind::IncompleteSummaryCoverage,
        "incomplete_capture_coverage" => ExceptionKind::IncompleteCaptureCoverage,
        _ => return None,
    })
}

fn parse_revision_verdict(value: &str) -> Option<RevisionVerdict> {
    Some(match value {
        "passed_for_recorded_revision" => RevisionVerdict::PassedForRecordedRevision,
        "passed_before_later_change" => RevisionVerdict::PassedBeforeLaterChange,
        "failed_for_recorded_revision" => RevisionVerdict::FailedForRecordedRevision,
        "no_applicable_check_recorded" => RevisionVerdict::NoApplicableCheckRecorded,
        "revision_or_coverage_unknown" => RevisionVerdict::RevisionOrCoverageUnknown,
        _ => return None,
    })
}

fn revision_gap_token(gap: RevisionEvidenceGap) -> &'static str {
    match gap {
        RevisionEvidenceGap::NoRecordedCheck => "no_recorded_check",
        RevisionEvidenceGap::NoRecordedArtifactRevision => "no_recorded_artifact_revision",
        RevisionEvidenceGap::SelectedArtifactRevisionNotExact => {
            "selected_artifact_revision_not_exact"
        }
        RevisionEvidenceGap::MissingExactLink => "missing_exact_link",
        RevisionEvidenceGap::NonExactLink => "non_exact_link",
        RevisionEvidenceGap::ConflictingExactLinks => "conflicting_exact_links",
        RevisionEvidenceGap::LinkedDifferentRevision => "linked_different_revision",
        RevisionEvidenceGap::LaterChangeAfterPass => "later_change_after_pass",
        RevisionEvidenceGap::OrderingUnknown => "ordering_unknown",
        RevisionEvidenceGap::ResultUnknown => "result_unknown",
        RevisionEvidenceGap::PartialOutcomeCoverage => "partial_outcome_coverage",
        RevisionEvidenceGap::ArtifactLimitReached => "artifact_limit_reached",
        RevisionEvidenceGap::LinkLimitReached => "link_limit_reached",
        RevisionEvidenceGap::ContradictionLimitReached => "contradiction_limit_reached",
        RevisionEvidenceGap::EvidenceReferenceLimitReached => "evidence_reference_limit_reached",
    }
}

fn parse_revision_gap(value: &str) -> Option<RevisionEvidenceGap> {
    Some(match value {
        "no_recorded_check" => RevisionEvidenceGap::NoRecordedCheck,
        "no_recorded_artifact_revision" => RevisionEvidenceGap::NoRecordedArtifactRevision,
        "selected_artifact_revision_not_exact" => {
            RevisionEvidenceGap::SelectedArtifactRevisionNotExact
        }
        "missing_exact_link" => RevisionEvidenceGap::MissingExactLink,
        "non_exact_link" => RevisionEvidenceGap::NonExactLink,
        "conflicting_exact_links" => RevisionEvidenceGap::ConflictingExactLinks,
        "linked_different_revision" => RevisionEvidenceGap::LinkedDifferentRevision,
        "later_change_after_pass" => RevisionEvidenceGap::LaterChangeAfterPass,
        "ordering_unknown" => RevisionEvidenceGap::OrderingUnknown,
        "result_unknown" => RevisionEvidenceGap::ResultUnknown,
        "partial_outcome_coverage" => RevisionEvidenceGap::PartialOutcomeCoverage,
        "artifact_limit_reached" => RevisionEvidenceGap::ArtifactLimitReached,
        "link_limit_reached" => RevisionEvidenceGap::LinkLimitReached,
        "contradiction_limit_reached" => RevisionEvidenceGap::ContradictionLimitReached,
        "evidence_reference_limit_reached" => RevisionEvidenceGap::EvidenceReferenceLimitReached,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredGroup {
    NewWaits,
    Finishes,
    Recoveries,
    VerificationGaps,
}

impl From<DecisionChangeGroup> for StoredGroup {
    fn from(group: DecisionChangeGroup) -> Self {
        match group {
            DecisionChangeGroup::NewWaits => Self::NewWaits,
            DecisionChangeGroup::Finishes => Self::Finishes,
            DecisionChangeGroup::Recoveries => Self::Recoveries,
            DecisionChangeGroup::VerificationGaps => Self::VerificationGaps,
        }
    }
}

impl From<StoredGroup> for DecisionChangeGroup {
    fn from(group: StoredGroup) -> Self {
        match group {
            StoredGroup::NewWaits => Self::NewWaits,
            StoredGroup::Finishes => Self::Finishes,
            StoredGroup::Recoveries => Self::Recoveries,
            StoredGroup::VerificationGaps => Self::VerificationGaps,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredExceptionScope {
    source_id: String,
    session_id: Option<String>,
    worker_id: Option<String>,
    turn_id: Option<String>,
}

impl From<&ExceptionScope> for StoredExceptionScope {
    fn from(scope: &ExceptionScope) -> Self {
        Self {
            source_id: scope.source_id.as_str().to_owned(),
            session_id: scope.session_id.clone(),
            worker_id: scope.worker_id.clone(),
            turn_id: scope.turn_id.clone(),
        }
    }
}

impl StoredExceptionScope {
    fn to_scope(&self) -> Result<ExceptionScope, ()> {
        Ok(ExceptionScope {
            source_id: ExtensionId::parse(self.source_id.clone()).map_err(|_| ())?,
            session_id: self.session_id.clone(),
            worker_id: self.worker_id.clone(),
            turn_id: self.turn_id.clone(),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StoredAnchor {
    Fact { event_id: String, revision: u32 },
    Coverage,
}

impl From<&ExceptionIdentityAnchor> for StoredAnchor {
    fn from(anchor: &ExceptionIdentityAnchor) -> Self {
        match anchor {
            ExceptionIdentityAnchor::Fact { event_id, revision } => Self::Fact {
                event_id: event_id.clone(),
                revision: *revision,
            },
            ExceptionIdentityAnchor::Coverage => Self::Coverage,
        }
    }
}

impl StoredAnchor {
    fn to_anchor(&self) -> ExceptionIdentityAnchor {
        match self {
            Self::Fact { event_id, revision } => ExceptionIdentityAnchor::Fact {
                event_id: event_id.clone(),
                revision: *revision,
            },
            Self::Coverage => ExceptionIdentityAnchor::Coverage,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredCandidateId {
    kind: String,
    scope: StoredExceptionScope,
    anchor: StoredAnchor,
}

impl From<&ExceptionCandidateId> for StoredCandidateId {
    fn from(id: &ExceptionCandidateId) -> Self {
        Self {
            kind: exception_kind_token(id.kind).to_owned(),
            scope: StoredExceptionScope::from(&id.scope),
            anchor: StoredAnchor::from(&id.anchor),
        }
    }
}

impl StoredCandidateId {
    fn to_id(&self) -> Result<ExceptionCandidateId, ()> {
        let kind = parse_exception_kind(&self.kind).ok_or(())?;
        Ok(ExceptionCandidateId {
            category: kind.category(),
            kind,
            scope: self.scope.to_scope()?,
            anchor: self.anchor.to_anchor(),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredOutcomeScope {
    source_id: String,
    session_id: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
}

impl From<&OutcomeScopeKey> for StoredOutcomeScope {
    fn from(scope: &OutcomeScopeKey) -> Self {
        Self {
            source_id: scope.source_id.as_str().to_owned(),
            session_id: scope.session_id.clone(),
            worker_id: scope.worker_id.clone(),
            turn_id: scope.turn_id.clone(),
        }
    }
}

impl StoredOutcomeScope {
    fn to_scope(&self) -> Result<OutcomeScopeKey, ()> {
        Ok(OutcomeScopeKey {
            source_id: ExtensionId::parse(self.source_id.clone()).map_err(|_| ())?,
            session_id: self.session_id.clone(),
            worker_id: self.worker_id.clone(),
            turn_id: self.turn_id.clone(),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredFactIdentity {
    source_id: String,
    session_id: Option<String>,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    event_id: String,
    revision: u32,
}

impl From<&DecisionFactIdentity> for StoredFactIdentity {
    fn from(fact: &DecisionFactIdentity) -> Self {
        Self {
            source_id: fact.source_id.as_str().to_owned(),
            session_id: fact.session_id.clone(),
            worker_id: fact.worker_id.clone(),
            turn_id: fact.turn_id.clone(),
            operation_id: fact.operation_id.clone(),
            event_id: fact.event_id.clone(),
            revision: fact.revision,
        }
    }
}

impl StoredFactIdentity {
    fn to_fact(&self) -> Result<DecisionFactIdentity, ()> {
        Ok(DecisionFactIdentity {
            source_id: ExtensionId::parse(self.source_id.clone()).map_err(|_| ())?,
            session_id: self.session_id.clone(),
            worker_id: self.worker_id.clone(),
            turn_id: self.turn_id.clone(),
            operation_id: self.operation_id.clone(),
            event_id: self.event_id.clone(),
            revision: self.revision,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredRecoveryIdentity {
    scope: StoredOutcomeScope,
    operation_id: Option<String>,
    fact: StoredFactIdentity,
}

impl From<&RecoveryIdentity> for StoredRecoveryIdentity {
    fn from(identity: &RecoveryIdentity) -> Self {
        Self {
            scope: StoredOutcomeScope::from(&identity.scope),
            operation_id: identity.operation_id.clone(),
            fact: StoredFactIdentity::from(&identity.fact),
        }
    }
}

impl StoredRecoveryIdentity {
    fn to_identity(&self) -> Result<RecoveryIdentity, ()> {
        Ok(RecoveryIdentity::new(
            self.scope.to_scope()?,
            self.operation_id.clone(),
            self.fact.to_fact()?,
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredCheckScope {
    scope: StoredOutcomeScope,
    check: String,
}

impl StoredCheckScope {
    fn to_check(&self) -> Result<CheckScopeKey, ()> {
        Ok(CheckScopeKey {
            scope: self.scope.to_scope()?,
            check: self.check.clone(),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredVerificationGapIdentity {
    scope: StoredOutcomeScope,
    check: Option<StoredCheckScope>,
    verdict: String,
    gap: Option<String>,
}

impl From<&VerificationGapIdentity> for StoredVerificationGapIdentity {
    fn from(identity: &VerificationGapIdentity) -> Self {
        Self {
            scope: StoredOutcomeScope::from(&identity.scope),
            check: identity.check.as_ref().map(|check| StoredCheckScope {
                scope: StoredOutcomeScope::from(&check.scope),
                check: check.check.clone(),
            }),
            verdict: identity.verdict.as_str().to_owned(),
            gap: identity.gap.map(revision_gap_token).map(str::to_owned),
        }
    }
}

impl StoredVerificationGapIdentity {
    fn to_identity(&self) -> Result<VerificationGapIdentity, ()> {
        let gap = match self.gap.as_deref() {
            None => None,
            Some(value) => Some(parse_revision_gap(value).ok_or(())?),
        };
        Ok(VerificationGapIdentity::new(
            self.scope.to_scope()?,
            self.check
                .as_ref()
                .map(StoredCheckScope::to_check)
                .transpose()?,
            parse_revision_verdict(&self.verdict).ok_or(())?,
            gap,
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredIdentity {
    NewWait { candidate: StoredCandidateId },
    Finish { candidate: StoredCandidateId },
    Recovery { recovery: StoredRecoveryIdentity },
    VerificationGap { gap: StoredVerificationGapIdentity },
}

impl StoredIdentity {
    fn from_identity(identity: &DecisionCursorIdentity) -> Self {
        match identity {
            DecisionCursorIdentity::NewWait(id) => Self::NewWait {
                candidate: StoredCandidateId::from(id),
            },
            DecisionCursorIdentity::Finish(id) => Self::Finish {
                candidate: StoredCandidateId::from(id),
            },
            DecisionCursorIdentity::Recovery(identity) => Self::Recovery {
                recovery: StoredRecoveryIdentity::from(identity),
            },
            DecisionCursorIdentity::VerificationGap(identity) => Self::VerificationGap {
                gap: StoredVerificationGapIdentity::from(identity),
            },
        }
    }

    fn to_identity(&self) -> Result<DecisionCursorIdentity, ()> {
        Ok(match self {
            Self::NewWait { candidate } => DecisionCursorIdentity::NewWait(candidate.to_id()?),
            Self::Finish { candidate } => DecisionCursorIdentity::Finish(candidate.to_id()?),
            Self::Recovery { recovery } => {
                DecisionCursorIdentity::Recovery(recovery.to_identity()?)
            }
            Self::VerificationGap { gap } => {
                DecisionCursorIdentity::VerificationGap(gap.to_identity()?)
            }
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredCursorRevision {
    group: StoredGroup,
    identity: StoredIdentity,
    revision: u64,
    stable_sequence: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredCursor {
    history_identity: String,
    snapshot_id: String,
    sequence: u64,
    revisions: Vec<StoredCursorRevision>,
}

impl StoredCursor {
    fn from_cursor(cursor: &DecisionCursor) -> Self {
        Self {
            history_identity: cursor.history_identity.clone(),
            snapshot_id: cursor.snapshot_id.to_string(),
            sequence: cursor.sequence,
            revisions: cursor
                .revisions
                .iter()
                .map(|entry| StoredCursorRevision {
                    group: StoredGroup::from(entry.group),
                    identity: StoredIdentity::from_identity(&entry.identity),
                    revision: entry.revision,
                    stable_sequence: entry.stable_sequence,
                })
                .collect(),
        }
    }

    fn to_decision_cursor(&self) -> Result<DecisionCursor, ()> {
        let snapshot_id: ReadSnapshot = self.snapshot_id.parse().map_err(|_| ())?;
        let mut revisions = Vec::with_capacity(self.revisions.len());
        for entry in &self.revisions {
            let group = DecisionChangeGroup::from(entry.group);
            let identity = entry.identity.to_identity()?;
            if identity.group() != group {
                return Err(());
            }
            revisions.push(DecisionCursorRevision {
                group,
                identity,
                revision: entry.revision,
                stable_sequence: entry.stable_sequence,
            });
        }
        let cursor = DecisionCursor {
            history_identity: self.history_identity.clone(),
            snapshot_id,
            sequence: self.sequence,
            revisions,
        };
        cursor.validate().map_err(|_| ())?;
        Ok(cursor)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredBookmarkKey {
    source_id: String,
    session_id: String,
    worker_id: Option<String>,
    kind: String,
    anchor: String,
    revision: u64,
}

impl From<&DecisionBookmarkKey> for StoredBookmarkKey {
    fn from(key: &DecisionBookmarkKey) -> Self {
        Self {
            source_id: key.source_id.as_str().to_owned(),
            session_id: key.session_id.clone(),
            worker_id: key.worker_id.clone(),
            kind: key.kind.clone(),
            anchor: key.anchor.clone(),
            revision: key.revision,
        }
    }
}

impl StoredBookmarkKey {
    fn to_key(&self) -> Result<DecisionBookmarkKey, ()> {
        let source = ExtensionId::parse(self.source_id.clone()).map_err(|_| ())?;
        DecisionBookmarkKey::new(
            source,
            self.session_id.clone(),
            self.worker_id.clone(),
            self.kind.clone(),
            self.anchor.clone(),
            self.revision,
        )
        .map_err(|_| ())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredCounts {
    new_waits: usize,
    finishes: usize,
    recoveries: usize,
    verification_gaps: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StoredReviewScope {
    DisplayedChanges,
    Group { group: StoredGroup },
    Entry { group: StoredGroup },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredReviewRecord {
    id: u64,
    acknowledged_at_unix_ns: u64,
    scope: StoredReviewScope,
    counts: StoredCounts,
    entry_count: usize,
    keys: Vec<StoredBookmarkKey>,
    changed_baseline: bool,
    previous_baseline: Option<StoredCursor>,
    undone_at_unix_ns: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct JournalFile {
    version: u32,
    history_binding: String,
    baseline: Option<StoredCursor>,
    records: Vec<StoredReviewRecord>,
    next_record_id: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    use agenturm_kernel::decision_delta::{
        DecisionDeltaStatus, DecisionRevisions, DecisionSnapshotCoverage,
    };
    use agenturm_kernel::exception_candidates::{ExceptionIdentityAnchor, ExceptionKind};

    static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

    const HISTORY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HISTORY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const INCARNATION_A: &str = "01111111111111111111111111111111";
    const INCARNATION_B: &str = "02222222222222222222222222222222";

    struct Scratch {
        root: PathBuf,
        history: PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let sequence = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "agenturm-decision-visits-{}-{}-{}",
                std::process::id(),
                sequence,
                now_unix_ns().unwrap_or(1)
            ));
            fs::create_dir_all(&root).unwrap();
            let history = root.join("history.sqlite");
            fs::write(&history, b"retained-history-sentinel").unwrap();
            Self { root, history }
        }

        fn journal(&self) -> PathBuf {
            let canonical = self.history.canonicalize().unwrap();
            let mut path = canonical.as_os_str().to_owned();
            path.push(JOURNAL_SUFFIX);
            PathBuf::from(path)
        }

        fn bookmarks(&self) -> PathBuf {
            let canonical = self.history.canonicalize().unwrap();
            let mut path = canonical.as_os_str().to_owned();
            path.push(BOOKMARK_SUFFIX);
            PathBuf::from(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn read_optional(path: &Path) -> Option<Vec<u8>> {
        fs::read(path).ok()
    }

    fn source() -> ExtensionId {
        ExtensionId::parse("harness.synthetic-visits").unwrap()
    }

    fn snapshot(watermark: u64, incarnation: &str) -> ReadSnapshot {
        ReadSnapshot::new(
            watermark,
            Some(
                incarnation
                    .parse::<agenturm_kernel::ReadIncarnation>()
                    .unwrap(),
            ),
        )
    }

    fn outcome_scope(session: &str) -> OutcomeScopeKey {
        OutcomeScopeKey {
            source_id: source(),
            session_id: session.into(),
            worker_id: None,
            turn_id: Some("turn-a".into()),
        }
    }

    fn candidate_id(
        kind: ExceptionKind,
        session: &str,
        event_id: &str,
        revision: u32,
    ) -> ExceptionCandidateId {
        ExceptionCandidateId {
            category: kind.category(),
            kind,
            scope: ExceptionScope {
                source_id: source(),
                session_id: Some(session.into()),
                worker_id: None,
                turn_id: Some("turn-a".into()),
            },
            anchor: ExceptionIdentityAnchor::Fact {
                event_id: event_id.into(),
                revision,
            },
        }
    }

    fn wait(
        stable_sequence: u64,
        session: &str,
        event_id: &str,
        revision: u32,
    ) -> DecisionRevision<ExceptionCandidateId> {
        DecisionRevision::new(
            candidate_id(ExceptionKind::PendingRequest, session, event_id, revision),
            stable_sequence,
            u64::from(revision),
            Some(1_700_000_000_000_000_000 + stable_sequence),
        )
    }

    fn finish(
        stable_sequence: u64,
        session: &str,
        event_id: &str,
        revision: u32,
    ) -> DecisionRevision<ExceptionCandidateId> {
        DecisionRevision::new(
            candidate_id(ExceptionKind::AgentCompleted, session, event_id, revision),
            stable_sequence,
            u64::from(revision),
            Some(1_700_000_000_000_000_000 + stable_sequence),
        )
    }

    fn recovery(
        stable_sequence: u64,
        session: &str,
        event_id: &str,
        revision: u32,
    ) -> DecisionRevision<RecoveryIdentity> {
        let fact = DecisionFactIdentity {
            source_id: source(),
            session_id: Some(session.into()),
            worker_id: None,
            turn_id: Some("turn-a".into()),
            operation_id: Some("op-retry".into()),
            event_id: event_id.into(),
            revision,
        };
        let identity = RecoveryIdentity::new(outcome_scope(session), Some("op-retry".into()), fact);
        DecisionRevision::new(
            identity,
            stable_sequence,
            u64::from(revision),
            Some(1_700_000_000_000_000_000 + stable_sequence),
        )
    }

    fn gap(
        stable_sequence: u64,
        session: &str,
        check: &str,
        revision: u64,
    ) -> DecisionRevision<VerificationGapIdentity> {
        let scope = outcome_scope(session);
        let identity = VerificationGapIdentity::new(
            scope.clone(),
            Some(CheckScopeKey {
                scope,
                check: check.into(),
            }),
            RevisionVerdict::RevisionOrCoverageUnknown,
            Some(RevisionEvidenceGap::MissingExactLink),
        );
        DecisionRevision::new(
            identity,
            stable_sequence,
            revision,
            Some(1_700_000_000_000_000_000 + stable_sequence),
        )
    }

    fn current_state(
        history_identity: &str,
        watermark: u64,
        incarnation: &str,
        revisions: DecisionRevisions,
    ) -> DecisionCurrentState {
        DecisionCurrentState {
            history_identity: history_identity.into(),
            snapshot_id: snapshot(watermark, incarnation),
            coverage: DecisionSnapshotCoverage::default(),
            revisions,
        }
    }

    fn catalog() -> VisitCatalog {
        let mut catalog = VisitCatalog::default();
        catalog.insert_source("harness.synthetic-visits", "Synthetic runtime");
        catalog.insert_owner(
            "harness.synthetic-visits",
            "session-wait",
            None,
            VisitOwnerLabel::new(
                Some("Fix the permission prompt".into()),
                Some("checkout".into()),
                "Synthetic runtime",
                None,
            ),
        );
        catalog.insert_owner(
            "harness.synthetic-visits",
            "session-finish",
            None,
            VisitOwnerLabel::new(
                Some("Retry the failing suite".into()),
                Some("checkout".into()),
                "Synthetic runtime",
                None,
            ),
        );
        catalog
    }

    fn blank_current(watermark: u64) -> DecisionCurrentState {
        current_state(
            HISTORY_A,
            watermark,
            INCARNATION_A,
            DecisionRevisions::default(),
        )
    }

    fn start_tracking(visits: &DecisionVisits, at: u64) -> VisitState {
        let current = blank_current(at);
        let state = visits.state(&current, &catalog());
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        match outcome {
            VisitAckOutcome::Applied { state, .. } => state,
            other => panic!("expected applied baseline, got {other:?}"),
        }
    }

    fn wait_current(watermark: u64, wait_seq: u64) -> DecisionCurrentState {
        current_state(
            HISTORY_A,
            watermark,
            INCARNATION_A,
            DecisionRevisions {
                new_waits: vec![wait(wait_seq, "session-wait", "wait-event", 0)],
                ..DecisionRevisions::default()
            },
        )
    }

    #[test]
    fn first_launch_does_not_create_state_or_fabricate_backlog() {
        let scratch = Scratch::new();
        let history_before = fs::read(&scratch.history).unwrap();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        let current = wait_current(10, 5);
        let state = visits.state(&current, &catalog());
        assert_eq!(state.availability, VisitAvailability::Ready);
        assert_eq!(state.coverage.status, DecisionDeltaStatus::FirstVisit);
        assert_eq!(state.counts.total(), 0);
        assert!(state.groups.values().all(|group| group.entries.is_empty()));
        assert!(state.reviewed_history.is_empty());
        assert!(!scratch.journal().exists());
        assert!(!scratch.bookmarks().exists());
        assert_eq!(fs::read(&scratch.history).unwrap(), history_before);

        // Opening/drawing-like repeated reads still do not create state or clear
        // a first visit into an all-clear baseline.
        let again = visits.state(&current, &catalog());
        assert_eq!(again.coverage.status, DecisionDeltaStatus::FirstVisit);
        assert!(!scratch.journal().exists());
        assert!(!scratch.bookmarks().exists());
        assert_eq!(fs::read(&scratch.history).unwrap(), history_before);
    }

    #[test]
    fn opening_home_never_clears_pending_changes() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        let first = start_tracking(&visits, 10);
        assert!(first.displayed.baseline.is_some());
        let journal_before = fs::read(scratch.journal()).unwrap();
        let bookmarks_before = read_optional(&scratch.bookmarks());

        let current = wait_current(11, 11);
        let opened = visits.state(&current, &catalog());
        assert_eq!(opened.coverage.status, DecisionDeltaStatus::Continuing);
        assert_eq!(opened.counts.new_waits, 1);
        assert_eq!(
            opened.groups[&DecisionChangeGroup::NewWaits].entries.len(),
            1
        );
        let opened_again = visits.state(&current, &catalog());
        assert_eq!(opened_again.counts, opened.counts);
        assert_eq!(
            opened_again.displayed.baseline, opened.displayed.baseline,
            "opening Home must not advance the cursor"
        );
        assert_eq!(fs::read(scratch.journal()).unwrap(), journal_before);
        assert_eq!(read_optional(&scratch.bookmarks()), bookmarks_before);
    }

    #[test]
    fn deliberate_acknowledgement_advances_displayed_baseline_and_persists_across_restart() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let current = wait_current(11, 11);
        let state = visits.state(&current, &catalog());
        let key_before = state.displayed.baseline.clone();
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        let VisitAckOutcome::Applied {
            state: updated,
            reviewed,
            newly_reviewed,
            cursor_advanced,
            pending_after,
            ..
        } = outcome
        else {
            panic!("expected applied ack, got {outcome:?}");
        };
        assert_eq!(reviewed, 1);
        assert_eq!(newly_reviewed, 1);
        assert!(cursor_advanced);
        assert_eq!(pending_after, 0);
        assert_eq!(updated.counts.total(), 0);
        assert_eq!(updated.reviewed_history.len(), 2);
        assert!(updated.reviewed_history[0].can_undo);
        assert_eq!(updated.reviewed_history[0].entry_count, 1);
        assert_ne!(updated.displayed.baseline, key_before);

        // A6 exact key was stored and the archive was not mutated.
        let after_ack_current = wait_current(11, 11);
        let reopened = DecisionVisits::open(&scratch.history).unwrap();
        let persisted = reopened.state(&after_ack_current, &catalog());
        assert_eq!(persisted.coverage.status, DecisionDeltaStatus::Continuing);
        assert_eq!(persisted.counts.total(), 0);
        assert_eq!(persisted.reviewed_history.len(), 2);
        assert_eq!(
            persisted.reviewed_history[0].id,
            updated.reviewed_history[0].id
        );
        assert_eq!(
            fs::read(&scratch.history).unwrap(),
            b"retained-history-sentinel"
        );
        assert!(scratch.bookmarks().exists());

        // Replaying the exact acknowledged identity/revision is not new, while
        // a genuinely new occurrence after restart still appears pending.
        let replay = wait_current(12, 12);
        let replay_state = reopened.state(&replay, &catalog());
        assert_eq!(replay_state.counts.total(), 0);
        let later = current_state(
            HISTORY_A,
            12,
            INCARNATION_A,
            DecisionRevisions {
                new_waits: vec![wait(12, "session-wait", "wait-event-2", 0)],
                ..DecisionRevisions::default()
            },
        );
        let after = reopened.state(&later, &catalog());
        assert_eq!(after.counts.new_waits, 1);
    }

    #[test]
    fn concurrent_arrival_during_acknowledgement_is_not_suppressed() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let displayed_current = wait_current(11, 11);
        let displayed = visits.state(&displayed_current, &catalog());
        assert_eq!(displayed.counts.new_waits, 1);

        // Arrival happens after the summary was displayed but before the
        // operator's deliberate acknowledgement is applied.
        let arrived_current = current_state(
            HISTORY_A,
            12,
            INCARNATION_A,
            DecisionRevisions {
                new_waits: vec![wait(11, "session-wait", "wait-event", 0)],
                finishes: vec![finish(12, "session-finish", "finish-event", 0)],
                ..DecisionRevisions::default()
            },
        );
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: displayed.displayed.clone(),
            },
            &arrived_current,
            &catalog(),
        );
        let VisitAckOutcome::Applied {
            state,
            cursor_advanced,
            pending_after,
            ..
        } = outcome
        else {
            panic!("expected displayed scope ack, got {outcome:?}");
        };
        assert!(cursor_advanced);
        assert_eq!(pending_after, 1);
        assert_eq!(state.counts.new_waits, 0);
        assert_eq!(state.counts.finishes, 1);
        let finish_entry = &state.groups[&DecisionChangeGroup::Finishes].entries[0];
        assert!(!finish_entry.reviewed);
        assert!(matches!(
            finish_entry.identity,
            DecisionCursorIdentity::Finish(_)
        ));

        // Restart keeps the new arrival pending too.
        let reopened = DecisionVisits::open(&scratch.history).unwrap();
        let persisted = reopened.state(&arrived_current, &catalog());
        assert_eq!(persisted.counts.finishes, 1);
        assert_eq!(persisted.counts.new_waits, 0);
        assert!(
            persisted.reviewed_history.iter().any(
                |record| !record.undone && record.scope == VisitReviewedScope::DisplayedChanges
            )
        );
    }

    #[test]
    fn stale_scope_is_rejected_without_mutating_state() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let current = wait_current(11, 11);
        let state = visits.state(&current, &catalog());
        let journal_before = fs::read(scratch.journal()).unwrap();
        let bookmarks_before = read_optional(&scratch.bookmarks());

        // History identity changed.
        let changed_history = current_state(
            HISTORY_B,
            11,
            INCARNATION_A,
            DecisionRevisions {
                new_waits: vec![wait(11, "session-wait", "wait-event", 0)],
                ..DecisionRevisions::default()
            },
        );
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &changed_history,
            &catalog(),
        );
        assert!(matches!(
            outcome,
            VisitAckOutcome::Stale {
                reason: VisitStaleReason::HistoryChanged,
                ..
            }
        ));

        // Read incarnation changed.
        let changed_incarnation = current_state(
            HISTORY_A,
            11,
            INCARNATION_B,
            DecisionRevisions {
                new_waits: vec![wait(11, "session-wait", "wait-event", 0)],
                ..DecisionRevisions::default()
            },
        );
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &changed_incarnation,
            &catalog(),
        );
        assert!(matches!(
            outcome,
            VisitAckOutcome::Stale {
                reason: VisitStaleReason::ReadIncarnationChanged,
                ..
            }
        ));

        // Read position regressed.
        let regressed = blank_current(9);
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &regressed,
            &catalog(),
        );
        assert!(matches!(
            outcome,
            VisitAckOutcome::Stale {
                reason: VisitStaleReason::HistoryRegressed,
                ..
            }
        ));

        // Another client advanced the baseline while this view was open.
        let other = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(other, VisitAckOutcome::Applied { .. }));
        let journal_after_other = fs::read(scratch.journal()).unwrap();
        let bookmarks_after_other = read_optional(&scratch.bookmarks());
        let stale_replay = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(
            stale_replay,
            VisitAckOutcome::Stale {
                reason: VisitStaleReason::BaselineChanged,
                ..
            }
        ));
        assert_eq!(fs::read(scratch.journal()).unwrap(), journal_after_other);
        assert_eq!(read_optional(&scratch.bookmarks()), bookmarks_after_other);
        assert_ne!(journal_after_other, journal_before);
        assert_ne!(bookmarks_after_other, bookmarks_before);
    }

    #[test]
    fn invalid_or_truncated_displayed_scope_cannot_advance_cursor() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let current = wait_current(11, 11);
        let state = visits.state(&current, &catalog());
        let mut displayed = state.displayed.clone();
        displayed.coverage_complete = false;
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed,
            },
            &current,
            &catalog(),
        );
        assert!(matches!(
            outcome,
            VisitAckOutcome::Rejected {
                reason: VisitRejectReason::IncompleteDisplayedScope,
                ..
            }
        ));
        let baseline_before = state.displayed.baseline.clone();
        let after = visits.state(&current, &catalog());
        assert_eq!(after.displayed.baseline, baseline_before);
        assert_eq!(after.counts.new_waits, 1);

        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::Entry {
                    group: DecisionChangeGroup::NewWaits,
                    identity: DecisionCursorIdentity::NewWait(candidate_id(
                        ExceptionKind::PendingRequest,
                        "session-other",
                        "other",
                        0,
                    )),
                    revision: 0,
                },
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(
            outcome,
            VisitAckOutcome::Rejected {
                reason: VisitRejectReason::EntryOutsideScope,
                ..
            }
        ));
    }

    #[test]
    fn group_and_entry_reviews_do_not_advance_cursor_and_undo_restores_pending() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let current = current_state(
            HISTORY_A,
            12,
            INCARNATION_A,
            DecisionRevisions {
                new_waits: vec![wait(11, "session-wait", "wait-event", 0)],
                finishes: vec![finish(12, "session-finish", "finish-event", 0)],
                ..DecisionRevisions::default()
            },
        );
        let state = visits.state(&current, &catalog());
        let baseline = state.displayed.baseline.clone();
        let identity = state.groups[&DecisionChangeGroup::Finishes].entries[0]
            .identity
            .clone();
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::Entry {
                    group: DecisionChangeGroup::Finishes,
                    identity: identity.clone(),
                    revision: 0,
                },
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        let VisitAckOutcome::Applied {
            state: after_entry,
            cursor_advanced,
            ..
        } = outcome
        else {
            panic!("expected entry ack applied");
        };
        assert!(!cursor_advanced);
        assert_eq!(after_entry.displayed.baseline, baseline);
        assert_eq!(after_entry.counts.total(), 2);
        assert!(after_entry.groups[&DecisionChangeGroup::Finishes].entries[0].reviewed);
        assert!(!after_entry.groups[&DecisionChangeGroup::NewWaits].entries[0].reviewed);

        // Undo the entry review: cursor never changed and exact key is revoked.
        let record_id = after_entry.reviewed_history[0].id;
        let outcome = visits.undo(
            &VisitUndoRequest {
                record_id,
                history_identity: HISTORY_A.into(),
                expected_baseline: after_entry.displayed.baseline.clone(),
            },
            &current,
            &catalog(),
        );
        let VisitUndoOutcome::Applied {
            state: after_undo,
            restored_baseline,
        } = outcome
        else {
            panic!("expected undo applied");
        };
        assert!(!restored_baseline);
        assert_eq!(after_undo.counts.total(), 2);
        assert!(!after_undo.groups[&DecisionChangeGroup::Finishes].entries[0].reviewed);
        assert!(after_undo.reviewed_history[0].undone);

        // Now review all displayed changes, which does advance the baseline,
        // then undo it and verify changes return from a restart.
        let state = visits.state(&current, &catalog());
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        let VisitAckOutcome::Applied {
            state: after_all,
            cursor_advanced,
            ..
        } = outcome
        else {
            panic!("expected displayed ack applied");
        };
        assert!(cursor_advanced);
        assert_eq!(after_all.counts.total(), 0);
        let latest_id = after_all
            .reviewed_history
            .iter()
            .find(|record| record.can_undo)
            .unwrap()
            .id;
        let outcome = visits.undo(
            &VisitUndoRequest {
                record_id: latest_id,
                history_identity: HISTORY_A.into(),
                expected_baseline: after_all.displayed.baseline.clone(),
            },
            &current,
            &catalog(),
        );
        let VisitUndoOutcome::Applied {
            state: restored,
            restored_baseline,
        } = outcome
        else {
            panic!("expected displayed undo applied");
        };
        assert!(restored_baseline);
        assert_eq!(restored.counts.total(), 2);
        let reopened = DecisionVisits::open(&scratch.history).unwrap();
        let persisted = reopened.state(&current, &catalog());
        assert_eq!(persisted.counts.total(), 2);
        assert_eq!(
            persisted
                .reviewed_history
                .iter()
                .filter(|record| record.can_undo)
                .count(),
            1,
            "only the earlier start-tracking baseline remains undoable"
        );
    }

    #[test]
    fn undo_rejections_and_stale_baseline_are_safe() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let current = wait_current(11, 11);
        let state = visits.state(&current, &catalog());
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        let VisitAckOutcome::Applied { state: after, .. } = outcome else {
            panic!("ack applied");
        };
        let record_id = after.reviewed_history[0].id;
        let outcome = visits.undo(
            &VisitUndoRequest {
                record_id,
                history_identity: HISTORY_A.into(),
                expected_baseline: Some(
                    DecisionCursor::new(HISTORY_A, snapshot(10, INCARNATION_A), 10).unwrap(),
                ),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(
            outcome,
            VisitUndoOutcome::Stale {
                reason: VisitStaleReason::BaselineChanged,
                ..
            }
        ));
        let outcome = visits.undo(
            &VisitUndoRequest {
                record_id,
                history_identity: HISTORY_B.into(),
                expected_baseline: after.displayed.baseline.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(
            outcome,
            VisitUndoOutcome::Stale {
                reason: VisitStaleReason::HistoryChanged,
                ..
            }
        ));
        let outcome = visits.undo(
            &VisitUndoRequest {
                record_id: record_id + 99,
                history_identity: HISTORY_A.into(),
                expected_baseline: after.displayed.baseline.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(outcome, VisitUndoOutcome::NotFound { .. }));
    }

    #[test]
    fn read_only_mode_and_read_only_files_do_not_mutate_or_lose_changes() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let first_wait = wait_current(11, 11);
        let state = visits.state(&first_wait, &catalog());
        let accepted = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &first_wait,
            &catalog(),
        );
        assert!(matches!(accepted, VisitAckOutcome::Applied { .. }));
        assert!(scratch.bookmarks().exists());
        let current = current_state(
            HISTORY_A,
            12,
            INCARNATION_A,
            DecisionRevisions {
                new_waits: vec![wait(12, "session-wait", "wait-event-later", 0)],
                ..DecisionRevisions::default()
            },
        );
        let journal_before = fs::read(scratch.journal()).unwrap();
        let bookmarks_before = read_optional(&scratch.bookmarks());

        let read_only = DecisionVisits::open_read_only(&scratch.history).unwrap();
        let state = read_only.state(&current, &catalog());
        assert!(matches!(
            state.availability,
            VisitAvailability::ReadOnly {
                reason: VisitStateIssue::ReadOnlyMode
            }
        ));
        assert_eq!(state.counts.new_waits, 1);
        let outcome = read_only.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(outcome, VisitAckOutcome::ReadOnly { .. }));
        let outcome = read_only.undo(
            &VisitUndoRequest {
                record_id: 2,
                history_identity: HISTORY_A.into(),
                expected_baseline: state.displayed.baseline.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(outcome, VisitUndoOutcome::ReadOnly { .. }));
        assert_eq!(fs::read(scratch.journal()).unwrap(), journal_before);
        assert_eq!(read_optional(&scratch.bookmarks()), bookmarks_before);
        assert_eq!(
            fs::read(&scratch.history).unwrap(),
            b"retained-history-sentinel"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(scratch.journal(), fs::Permissions::from_mode(0o400)).unwrap();
            fs::set_permissions(scratch.bookmarks(), fs::Permissions::from_mode(0o400)).unwrap();
            let opened = DecisionVisits::open(&scratch.history).unwrap();
            let state = opened.state(&current, &catalog());
            assert!(matches!(
                state.availability,
                VisitAvailability::ReadOnly {
                    reason: VisitStateIssue::FilePermissions
                }
            ));
            assert_eq!(state.counts.new_waits, 1);
            let outcome = opened.acknowledge(
                &VisitActionRequest {
                    scope: VisitAckScope::DisplayedChanges,
                    displayed: state.displayed.clone(),
                },
                &current,
                &catalog(),
            );
            assert!(matches!(outcome, VisitAckOutcome::ReadOnly { .. }));
            assert_eq!(fs::read(scratch.journal()).unwrap(), journal_before);
            assert_eq!(read_optional(&scratch.bookmarks()), bookmarks_before);
            fs::set_permissions(scratch.journal(), fs::Permissions::from_mode(0o600)).unwrap();
            fs::set_permissions(scratch.bookmarks(), fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    fn damaged_review_state_falls_back_and_never_writes() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let current = wait_current(11, 11);
        let journal = scratch.journal();
        fs::write(&journal, b"not-json").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let damaged_before = fs::read(&journal).unwrap();
        let bookmarks_before = read_optional(&scratch.bookmarks());
        let state = visits.state(&current, &catalog());
        assert!(matches!(
            state.availability,
            VisitAvailability::Damaged {
                reason: VisitStateIssue::CorruptState
            }
        ));
        assert_eq!(state.coverage.status, DecisionDeltaStatus::FirstVisit);
        assert_eq!(state.counts.total(), 0);
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(outcome, VisitAckOutcome::Damaged { .. }));
        assert_eq!(fs::read(&journal).unwrap(), damaged_before);
        assert_eq!(read_optional(&scratch.bookmarks()), bookmarks_before);

        // Restore valid journal, then damage the A6 sidecar.
        fs::remove_file(&journal).unwrap();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        fs::write(scratch.bookmarks(), b"not a sqlite database").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(scratch.bookmarks(), fs::Permissions::from_mode(0o600)).unwrap();
        }
        let damaged_bookmarks = read_optional(&scratch.bookmarks());
        let state = visits.state(&current, &catalog());
        assert!(matches!(
            state.availability,
            VisitAvailability::Damaged { .. }
        ));
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(outcome, VisitAckOutcome::Damaged { .. }));
        assert_eq!(read_optional(&scratch.bookmarks()), damaged_bookmarks);
        assert_eq!(
            fs::read(&scratch.history).unwrap(),
            b"retained-history-sentinel"
        );
    }

    #[test]
    fn reviewed_content_is_exact_and_journal_never_stores_task_labels() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let current = current_state(
            HISTORY_A,
            14,
            INCARNATION_A,
            DecisionRevisions {
                new_waits: vec![wait(11, "session-wait", "wait-event-secret", 0)],
                finishes: vec![finish(12, "session-finish", "finish-event-secret", 0)],
                recoveries: vec![recovery(13, "session-recover", "recover-event-secret", 1)],
                verification_gaps: vec![gap(14, "session-gap", "unit", 1)],
            },
        );
        let state = visits.state(&current, &catalog());
        assert_eq!(state.counts.total(), 4);
        assert_eq!(
            state.groups[&DecisionChangeGroup::Recoveries].entries.len(),
            1
        );
        assert_eq!(
            state.groups[&DecisionChangeGroup::VerificationGaps]
                .entries
                .len(),
            1
        );
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::Entry {
                    group: DecisionChangeGroup::NewWaits,
                    identity: state.groups[&DecisionChangeGroup::NewWaits].entries[0]
                        .identity
                        .clone(),
                    revision: 0,
                },
                displayed: state.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(outcome, VisitAckOutcome::Applied { .. }));
        // Deliberately acknowledging the displayed scope persists the exact
        // bounded cursor identities needed to rebuild the comparison after a
        // restart. Safe task/project/runtime labels never enter the journal.
        let after_entry = visits.state(&current, &catalog());
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: after_entry.displayed.clone(),
            },
            &current,
            &catalog(),
        );
        assert!(matches!(outcome, VisitAckOutcome::Applied { .. }));
        let journal_text = fs::read_to_string(scratch.journal()).unwrap();
        assert!(!journal_text.contains("Fix the permission prompt"));
        assert!(!journal_text.contains("checkout"));
        assert!(!journal_text.contains("Synthetic runtime"));
        assert!(journal_text.contains("wait-event-secret"));
        assert!(journal_text.contains("finish-event-secret"));
        assert!(journal_text.contains("recover-event-secret"));
        assert!(journal_text.contains("pending_request"));
        assert!(journal_text.contains("missing_exact_link"));

        let reopened = DecisionVisits::open(&scratch.history).unwrap();
        let restarted = reopened.state(&current, &catalog());
        assert_eq!(restarted.counts.total(), 0);
    }

    #[test]
    fn cursor_invalidation_and_expired_baseline_fail_closed_and_allow_deliberate_rebaseline() {
        let scratch = Scratch::new();
        let visits = DecisionVisits::open(&scratch.history).unwrap();
        start_tracking(&visits, 10);
        let invalidated = current_state(
            HISTORY_B,
            11,
            INCARNATION_A,
            DecisionRevisions {
                new_waits: vec![wait(11, "session-wait", "late-wait", 0)],
                ..DecisionRevisions::default()
            },
        );
        let state = visits.state(&invalidated, &catalog());
        assert_eq!(
            state.coverage.status,
            DecisionDeltaStatus::CursorInvalidated
        );
        assert_eq!(state.counts.total(), 0, "no fabricated backlog");
        assert!(state.can_acknowledge_displayed());
        let outcome = visits.acknowledge(
            &VisitActionRequest {
                scope: VisitAckScope::DisplayedChanges,
                displayed: state.displayed.clone(),
            },
            &invalidated,
            &catalog(),
        );
        assert!(matches!(outcome, VisitAckOutcome::Applied { .. }));
        let after = visits.state(&invalidated, &catalog());
        assert_eq!(after.coverage.status, DecisionDeltaStatus::Continuing);
        assert_eq!(after.counts.total(), 0);
    }

    #[test]
    fn visit_catalog_anonymous_owner_derives_task_not_untitled() {
        let mut catalog = VisitCatalog::default();
        catalog.insert_source("harness.synthetic-visits", "Pi");
        catalog.insert_owner(
            "harness.synthetic-visits",
            "session-anonymous",
            None,
            VisitOwnerLabel::new(None, Some("storefront".into()), "Pi", None),
        );
        let (task, owner) = catalog.resolve_owner(&source(), Some("session-anonymous"), None);
        assert_eq!(task, "storefront run");
        assert!(owner.contains("storefront"));
        assert!(!task.contains("Untitled"));
        assert!(!owner.contains("Untitled"));
    }
}
