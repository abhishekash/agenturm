//! Pure provider-neutral "changes since last visit" comparison.
//!
//! This module compares a bounded, trusted read cursor and the exact
//! revisions of current decision records against the recorded baseline from a
//! previous visit. It is deliberately independent from storage, application
//! adapters, native parsers and the UI.
//!
//! The four decision groups stay separate and each reports an exact count
//! plus bounded, inspectable identities:
//! - newly waiting requests (`new_waits`);
//! - newly finished runs and outcomes (`finishes`);
//! - recoveries anchored to an exact fact (`recoveries`);
//! - verification gaps anchored to an exact outcome/check scope
//!   (`verification_gaps`).
//!
//! Semantics kept explicit:
//! - A first visit never fabricates a backlog. It returns empty groups and a
//!   current baseline cursor for a later deliberate acknowledgement.
//! - Stable durable sequence, never recorded wall-clock time, decides whether
//!   an admission is newer than the cursor. Clock skew and late arrivals are
//!   therefore preserved by sequence order.
//! - A repeated read with the same cursor returns the same bounded groups; a
//!   replay with the returned baseline cursor, or a re-admitted duplicate of
//!   an acknowledged identity/revision, adds no duplicate change.
//! - Expired, invalidated, invalid or unbounded cursors fail closed with an
//!   explicit status and empty groups. They never turn retained history into a
//!   fabricated backlog.
//! - Partial current pages, collection limits and retained-history gaps are
//!   reported explicitly. Missing records are never treated as recoveries or
//!   other inferred changes.
//!
//! All cursor and result collections are bounded. Callers supply current
//! revisions projected from existing kernels contracts (for example
//! [`crate::exception_candidates`] and
//! [`crate::revision_verification`]); no provider-specific branch, raw
//! payload text or invented timestamp enters this comparison.

use std::collections::{BTreeMap, BTreeSet};

use crate::evidence_contracts::fact_scope;
use crate::exception_candidates::{
    ExceptionCandidate, ExceptionCandidateId, ExceptionIdentityAnchor,
};
use crate::revision_verification::{RevisionEvidenceGap, RevisionVerdict};
use crate::verification_outcome::{CheckScopeKey, OutcomeScopeKey};
use crate::work_summary::FactRef;
use crate::{ExtensionId, ReadSnapshot};

/// Maximum inspectable identities retained per decision group.
pub const MAX_DECISION_DELTA_GROUP_ENTRIES: usize = 32;
/// Maximum acknowledged identity revisions retained in one trusted cursor.
pub const MAX_DECISION_CURSOR_REVISIONS: usize = 128;
/// Maximum bounded history identity token length.
pub const MAX_DECISION_HISTORY_IDENTITY_BYTES: usize = 128;
const MAX_DECISION_IDENTITY_PART_BYTES: usize = 512;
const MAX_DECISION_EVENT_ID_BYTES: usize = 256;
const MAX_DECISION_DELTA_REASONS: usize = 16;

/// Closed decision groups reported by a delta. Groups are never collapsed
/// into one severity or one count.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DecisionChangeGroup {
    NewWaits,
    Finishes,
    Recoveries,
    VerificationGaps,
}

/// Exact identity of one admitted fact, using the same source/session/
/// worker/turn/operation/event/revision fields as [`FactRef`] without keeping
/// a recorded time or read snapshot in the identity key.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DecisionFactIdentity {
    pub source_id: ExtensionId,
    pub session_id: Option<String>,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: Option<String>,
    pub event_id: String,
    pub revision: u32,
}

impl DecisionFactIdentity {
    pub fn from_fact(fact: &FactRef) -> Self {
        Self {
            source_id: fact.source_id.clone(),
            session_id: fact.session_id.clone(),
            worker_id: fact.worker_id.clone(),
            turn_id: fact.turn_id.clone(),
            operation_id: fact.operation_id.clone(),
            event_id: fact.event_id.clone(),
            revision: fact.revision,
        }
    }

    fn is_valid(&self) -> bool {
        !self.source_id.as_str().is_empty()
            && self.session_id.as_deref().is_some_and(valid_required_part)
            && self.worker_id.as_deref().is_none_or(valid_required_part)
            && self.turn_id.as_deref().is_none_or(valid_required_part)
            && self.operation_id.as_deref().is_none_or(valid_required_part)
            && valid_event_id(&self.event_id)
    }
}

/// Exact identity of a recovery: the owning run scope, optional operation and
/// the exact recovery fact. A recovery is never inferred from a missing or
/// expired prior record.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct RecoveryIdentity {
    pub scope: OutcomeScopeKey,
    pub operation_id: Option<String>,
    pub fact: DecisionFactIdentity,
}

impl RecoveryIdentity {
    pub fn new(
        scope: OutcomeScopeKey,
        operation_id: Option<String>,
        fact: DecisionFactIdentity,
    ) -> Self {
        Self {
            scope,
            operation_id,
            fact,
        }
    }

    /// Exact recovery anchored to a session-scoped fact.
    pub fn from_fact(fact: &FactRef, operation_id: Option<String>) -> Option<Self> {
        let scope = fact_scope(fact)?;
        Some(Self {
            scope,
            operation_id,
            fact: DecisionFactIdentity::from_fact(fact),
        })
    }

    fn is_valid(&self) -> bool {
        valid_outcome_scope(&self.scope)
            && self.operation_id.as_deref().is_none_or(valid_required_part)
            && self.fact.is_valid()
            && self.fact.session_id.as_deref() == Some(self.scope.session_id.as_str())
            && self.fact.source_id == self.scope.source_id
            && self.fact.worker_id == self.scope.worker_id
            && self.fact.turn_id == self.scope.turn_id
            && self
                .operation_id
                .as_deref()
                .is_none_or(|operation| self.fact.operation_id.as_deref() == Some(operation))
    }
}

/// Exact identity of a verification gap on one run scope, optional exact
/// check anchor, closed revision verdict and optional closed gap reason.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct VerificationGapIdentity {
    pub scope: OutcomeScopeKey,
    pub check: Option<CheckScopeKey>,
    pub verdict: RevisionVerdict,
    pub gap: Option<RevisionEvidenceGap>,
}

impl VerificationGapIdentity {
    pub fn new(
        scope: OutcomeScopeKey,
        check: Option<CheckScopeKey>,
        verdict: RevisionVerdict,
        gap: Option<RevisionEvidenceGap>,
    ) -> Self {
        Self {
            scope,
            check,
            verdict,
            gap,
        }
    }

    fn is_valid(&self) -> bool {
        valid_outcome_scope(&self.scope)
            && self.check.as_ref().is_none_or(|check| {
                check.scope == self.scope
                    && valid_required_part(check.check.as_str())
                    && valid_required_part(&check.check)
            })
    }
}

/// One bounded revision of an exact decision identity. `stable_sequence` is
/// the durable admission/receipt sequence used for comparison; the optional
/// recorded timestamp is inspectable metadata only and never drives ordering
/// or inclusion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionRevision<T> {
    pub identity: T,
    pub stable_sequence: u64,
    pub revision: u64,
    pub observed_at_unix_ns: Option<u64>,
}

impl<T> DecisionRevision<T> {
    pub fn new(
        identity: T,
        stable_sequence: u64,
        revision: u64,
        observed_at_unix_ns: Option<u64>,
    ) -> Self {
        Self {
            identity,
            stable_sequence,
            revision,
            observed_at_unix_ns,
        }
    }
}

impl DecisionRevision<ExceptionCandidateId> {
    /// Reuse one exact ER exception candidate identity as a decision revision.
    /// The caller supplies the stable durable sequence of the carrying fact/
    /// candidate; coverage-anchored candidates use revision `0`.
    pub fn from_exception_candidate(candidate: &ExceptionCandidate, stable_sequence: u64) -> Self {
        let revision = match &candidate.id.anchor {
            ExceptionIdentityAnchor::Fact { revision, .. } => u64::from(*revision),
            ExceptionIdentityAnchor::Coverage => 0,
        };
        Self {
            identity: candidate.id.clone(),
            stable_sequence,
            revision,
            observed_at_unix_ns: candidate.observed_at_unix_ns,
        }
    }
}

/// Current bounded revisions for all four decision groups. The caller
/// supplies revisions projected from existing ER reducers; this module does
/// not parse providers or invent identities.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DecisionRevisions {
    pub new_waits: Vec<DecisionRevision<ExceptionCandidateId>>,
    pub finishes: Vec<DecisionRevision<ExceptionCandidateId>>,
    pub recoveries: Vec<DecisionRevision<RecoveryIdentity>>,
    pub verification_gaps: Vec<DecisionRevision<VerificationGapIdentity>>,
}

/// Explicit coverage of the current bounded view.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecisionSnapshotCoverage {
    /// The current page omitted older records.
    pub page_truncated: bool,
    /// A bounded collection or section limit was reached.
    pub collection_truncated: bool,
    /// Retained history is explicitly incomplete (for example a gap,
    /// unavailable reader or older-history omission).
    pub history_partial: bool,
    /// Oldest sequence still retained when the reader knows the retention
    /// floor. Used to detect partial history between the cursor and now.
    pub retained_floor_sequence: Option<u64>,
}

/// One bounded current decision view at a trusted read snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionCurrentState {
    pub history_identity: String,
    pub snapshot_id: ReadSnapshot,
    pub coverage: DecisionSnapshotCoverage,
    pub revisions: DecisionRevisions,
}

/// Exact identity retained by a trusted cursor. Group membership is part of
/// the key so one candidate cannot duplicate a change across groups.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DecisionCursorIdentity {
    NewWait(ExceptionCandidateId),
    Finish(ExceptionCandidateId),
    Recovery(RecoveryIdentity),
    VerificationGap(VerificationGapIdentity),
}

impl DecisionCursorIdentity {
    pub fn group(&self) -> DecisionChangeGroup {
        match self {
            Self::NewWait(_) => DecisionChangeGroup::NewWaits,
            Self::Finish(_) => DecisionChangeGroup::Finishes,
            Self::Recovery(_) => DecisionChangeGroup::Recoveries,
            Self::VerificationGap(_) => DecisionChangeGroup::VerificationGaps,
        }
    }

    fn is_valid(&self) -> bool {
        match self {
            Self::NewWait(id) | Self::Finish(id) => valid_exception_candidate_id(id),
            Self::Recovery(identity) => identity.is_valid(),
            Self::VerificationGap(identity) => identity.is_valid(),
        }
    }
}

/// One acknowledged identity/revision recorded in a trusted cursor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionCursorRevision {
    pub group: DecisionChangeGroup,
    pub identity: DecisionCursorIdentity,
    pub revision: u64,
    pub stable_sequence: u64,
}

/// Bounded trusted read cursor. It is valid only when its history identity is
/// bounded, its sequence does not exceed its snapshot watermark, and its
/// retained identity revisions are unique, valid and not newer than the
/// cursor sequence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionCursor {
    pub history_identity: String,
    pub snapshot_id: ReadSnapshot,
    pub sequence: u64,
    pub revisions: Vec<DecisionCursorRevision>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidDecisionCursor;

impl std::fmt::Display for InvalidDecisionCursor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("invalid bounded decision cursor")
    }
}

impl std::error::Error for InvalidDecisionCursor {}

impl DecisionCursor {
    /// Build an empty trusted cursor for one read snapshot baseline.
    pub fn new(
        history_identity: impl Into<String>,
        snapshot_id: ReadSnapshot,
        sequence: u64,
    ) -> Result<Self, InvalidDecisionCursor> {
        let cursor = Self {
            history_identity: history_identity.into(),
            snapshot_id,
            sequence,
            revisions: Vec::new(),
        };
        cursor.validate()?;
        Ok(cursor)
    }

    pub fn with_revisions(
        mut self,
        revisions: Vec<DecisionCursorRevision>,
    ) -> Result<Self, InvalidDecisionCursor> {
        self.revisions = revisions;
        self.validate()?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), InvalidDecisionCursor> {
        self.is_valid().then_some(()).ok_or(InvalidDecisionCursor)
    }

    pub fn is_valid(&self) -> bool {
        if !valid_history_identity(&self.history_identity)
            || self.sequence > self.snapshot_id.watermark()
            || self.revisions.len() > MAX_DECISION_CURSOR_REVISIONS
        {
            return false;
        }
        let mut seen = BTreeSet::new();
        self.revisions.iter().all(|entry| {
            entry.group == entry.identity.group()
                && entry.identity.is_valid()
                && entry.stable_sequence > 0
                && entry.stable_sequence <= self.sequence
                && seen.insert(entry.identity.clone())
        })
    }

    /// Revision already acknowledged for an exact identity group key.
    pub fn acknowledged_revision(&self, identity: &DecisionCursorIdentity) -> Option<u64> {
        self.revisions
            .iter()
            .find(|entry| &entry.identity == identity)
            .map(|entry| entry.revision)
    }

    fn revision_map(&self) -> BTreeMap<DecisionCursorIdentity, u64> {
        self.revisions
            .iter()
            .map(|entry| (entry.identity.clone(), entry.revision))
            .collect()
    }
}

/// Caller-supplied prior cursor state. `Expired` is an explicit store/reader
/// expiry result; `Trusted` is still validated before use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecisionCursorInput {
    FirstVisit,
    Expired,
    Trusted(DecisionCursor),
}

impl From<Option<DecisionCursor>> for DecisionCursorInput {
    fn from(cursor: Option<DecisionCursor>) -> Self {
        match cursor {
            Some(cursor) => Self::Trusted(cursor),
            None => Self::FirstVisit,
        }
    }
}

/// Basis of the delta comparison.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecisionDeltaStatus {
    /// No prior cursor: no backlog is fabricated.
    FirstVisit,
    /// Trusted cursor continued against the same history/incarnation.
    Continuing,
    /// The caller/store reported the prior cursor expired.
    CursorExpired,
    /// The supplied cursor failed bounded trusted-cursor validation.
    CursorInvalid,
    /// History identity, read incarnation or snapshot/sequence order no longer
    /// includes the prior cursor.
    CursorInvalidated,
    /// The current view itself lacks a valid bounded history identity.
    InvalidCurrentView,
}

/// Closed reasons why a delta is partial, bounded, or not a continuation.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DecisionDeltaReason {
    CursorExpired,
    CursorInvalid,
    HistoryIdentityChanged,
    ReadIncarnationChanged,
    SnapshotWatermarkRegressed,
    CursorSequenceRegressed,
    PartialCurrentPage,
    PartialCollection,
    PartialRetainedHistory,
    InvalidRevisionIgnored,
    GroupEntryLimitReached,
    CursorRevisionLimitReached,
    CurrentHistoryIdentityInvalid,
}

/// Explicit coverage and basis for one comparison.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionDeltaCoverage {
    pub status: DecisionDeltaStatus,
    pub snapshot_id: ReadSnapshot,
    pub current_sequence: u64,
    pub cursor_sequence: Option<u64>,
    pub page_truncated: bool,
    pub collection_truncated: bool,
    pub history_partial: bool,
    pub entries_truncated: bool,
    pub cursor_revisions_truncated: bool,
    pub ignored_revisions: usize,
    pub reasons: Vec<DecisionDeltaReason>,
}

impl DecisionDeltaCoverage {
    /// Complete only for a valid first visit or continuation whose current
    /// view and retained output were complete and valid.
    pub fn is_complete(&self) -> bool {
        matches!(
            self.status,
            DecisionDeltaStatus::FirstVisit | DecisionDeltaStatus::Continuing
        ) && !self.page_truncated
            && !self.collection_truncated
            && !self.history_partial
            && !self.entries_truncated
            && !self.cursor_revisions_truncated
            && self.ignored_revisions == 0
    }

    pub fn is_partial(&self) -> bool {
        !self.is_complete()
    }

    pub fn has_reason(&self, reason: DecisionDeltaReason) -> bool {
        self.reasons.contains(&reason)
    }
}

/// One bounded group result with the full count and retained inspectable
/// identities.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionChangeSet<T> {
    pub count: usize,
    pub entries: Vec<DecisionRevision<T>>,
    pub truncated: bool,
}

impl<T> Default for DecisionChangeSet<T> {
    fn default() -> Self {
        Self {
            count: 0,
            entries: Vec::new(),
            truncated: false,
        }
    }
}

impl<T> DecisionChangeSet<T> {
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn identities(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|entry| &entry.identity)
    }
}

/// Pure comparison result. `next_cursor` is the baseline for the current
/// bounded view; a caller advances durable state only after deliberate
/// acknowledgement of the displayed scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionDelta {
    pub coverage: DecisionDeltaCoverage,
    pub new_waits: DecisionChangeSet<ExceptionCandidateId>,
    pub finishes: DecisionChangeSet<ExceptionCandidateId>,
    pub recoveries: DecisionChangeSet<RecoveryIdentity>,
    pub verification_gaps: DecisionChangeSet<VerificationGapIdentity>,
    pub next_cursor: Option<DecisionCursor>,
}

impl DecisionDelta {
    pub fn total_count(&self) -> usize {
        self.new_waits.count
            + self.finishes.count
            + self.recoveries.count
            + self.verification_gaps.count
    }

    pub fn is_empty(&self) -> bool {
        self.total_count() == 0
    }

    pub fn group_count(&self, group: DecisionChangeGroup) -> usize {
        match group {
            DecisionChangeGroup::NewWaits => self.new_waits.count,
            DecisionChangeGroup::Finishes => self.finishes.count,
            DecisionChangeGroup::Recoveries => self.recoveries.count,
            DecisionChangeGroup::VerificationGaps => self.verification_gaps.count,
        }
    }
}

/// Compare the bounded trusted cursor against current decision revisions.
pub fn compute_decision_delta(
    cursor: DecisionCursorInput,
    current: &DecisionCurrentState,
) -> DecisionDelta {
    let current_sequence = current.snapshot_id.watermark();
    let mut coverage = DecisionDeltaCoverage {
        status: DecisionDeltaStatus::FirstVisit,
        snapshot_id: current.snapshot_id,
        current_sequence,
        cursor_sequence: None,
        page_truncated: current.coverage.page_truncated,
        collection_truncated: current.coverage.collection_truncated,
        history_partial: current.coverage.history_partial
            || current
                .coverage
                .retained_floor_sequence
                .is_some_and(|floor| floor > 1),
        entries_truncated: false,
        cursor_revisions_truncated: false,
        ignored_revisions: 0,
        reasons: Vec::new(),
    };
    if coverage.page_truncated {
        push_reason(
            &mut coverage.reasons,
            DecisionDeltaReason::PartialCurrentPage,
        );
    }
    if coverage.collection_truncated {
        push_reason(
            &mut coverage.reasons,
            DecisionDeltaReason::PartialCollection,
        );
    }
    if coverage.history_partial {
        push_reason(
            &mut coverage.reasons,
            DecisionDeltaReason::PartialRetainedHistory,
        );
    }

    if !valid_history_identity(&current.history_identity) {
        coverage.status = DecisionDeltaStatus::InvalidCurrentView;
        push_reason(
            &mut coverage.reasons,
            DecisionDeltaReason::CurrentHistoryIdentityInvalid,
        );
        return empty_delta(coverage, None);
    }

    let mut ignored = 0_usize;
    let normalized = NormalizedRevisions {
        new_waits: consolidate_revisions(
            &current.revisions.new_waits,
            valid_exception_candidate_id,
            current_sequence,
            &mut ignored,
        ),
        finishes: consolidate_revisions(
            &current.revisions.finishes,
            valid_exception_candidate_id,
            current_sequence,
            &mut ignored,
        ),
        recoveries: consolidate_revisions(
            &current.revisions.recoveries,
            RecoveryIdentity::is_valid,
            current_sequence,
            &mut ignored,
        ),
        verification_gaps: consolidate_revisions(
            &current.revisions.verification_gaps,
            VerificationGapIdentity::is_valid,
            current_sequence,
            &mut ignored,
        ),
    };
    coverage.ignored_revisions = ignored;
    if ignored > 0 {
        push_reason(
            &mut coverage.reasons,
            DecisionDeltaReason::InvalidRevisionIgnored,
        );
    }

    match cursor {
        DecisionCursorInput::FirstVisit => {
            coverage.status = DecisionDeltaStatus::FirstVisit;
            let next = build_next_cursor(current, &normalized, None, &mut coverage);
            empty_delta(coverage, Some(next))
        }
        DecisionCursorInput::Expired => {
            coverage.status = DecisionDeltaStatus::CursorExpired;
            push_reason(&mut coverage.reasons, DecisionDeltaReason::CursorExpired);
            let next = build_next_cursor(current, &normalized, None, &mut coverage);
            empty_delta(coverage, Some(next))
        }
        DecisionCursorInput::Trusted(cursor) => {
            if !cursor.is_valid() {
                coverage.status = DecisionDeltaStatus::CursorInvalid;
                push_reason(&mut coverage.reasons, DecisionDeltaReason::CursorInvalid);
                let next = build_next_cursor(current, &normalized, None, &mut coverage);
                return empty_delta(coverage, Some(next));
            }
            coverage.cursor_sequence = Some(cursor.sequence);
            let invalidation = if cursor.history_identity != current.history_identity {
                Some(DecisionDeltaReason::HistoryIdentityChanged)
            } else if cursor.snapshot_id.incarnation() != current.snapshot_id.incarnation() {
                Some(DecisionDeltaReason::ReadIncarnationChanged)
            } else if current.snapshot_id.watermark() < cursor.snapshot_id.watermark() {
                Some(DecisionDeltaReason::SnapshotWatermarkRegressed)
            } else if current_sequence < cursor.sequence {
                Some(DecisionDeltaReason::CursorSequenceRegressed)
            } else {
                None
            };
            if let Some(reason) = invalidation {
                coverage.status = DecisionDeltaStatus::CursorInvalidated;
                push_reason(&mut coverage.reasons, reason);
                let next = build_next_cursor(current, &normalized, None, &mut coverage);
                return empty_delta(coverage, Some(next));
            }

            coverage.status = DecisionDeltaStatus::Continuing;
            if current
                .coverage
                .retained_floor_sequence
                .is_some_and(|floor| floor > cursor.sequence)
            {
                coverage.history_partial = true;
                push_reason(
                    &mut coverage.reasons,
                    DecisionDeltaReason::PartialRetainedHistory,
                );
            }

            let seen = cursor.revision_map();
            let mut new_waits = Vec::new();
            for (identity, revision) in &normalized.new_waits {
                if is_new_revision(
                    &seen,
                    &DecisionCursorIdentity::NewWait((*identity).clone()),
                    revision,
                    cursor.sequence,
                ) {
                    new_waits.push(revision.clone());
                }
            }
            let mut finishes = Vec::new();
            for (identity, revision) in &normalized.finishes {
                if is_new_revision(
                    &seen,
                    &DecisionCursorIdentity::Finish((*identity).clone()),
                    revision,
                    cursor.sequence,
                ) {
                    finishes.push(revision.clone());
                }
            }
            let mut recoveries = Vec::new();
            for (identity, revision) in &normalized.recoveries {
                if is_new_revision(
                    &seen,
                    &DecisionCursorIdentity::Recovery((*identity).clone()),
                    revision,
                    cursor.sequence,
                ) {
                    recoveries.push(revision.clone());
                }
            }
            let mut verification_gaps = Vec::new();
            for (identity, revision) in &normalized.verification_gaps {
                if is_new_revision(
                    &seen,
                    &DecisionCursorIdentity::VerificationGap((*identity).clone()),
                    revision,
                    cursor.sequence,
                ) {
                    verification_gaps.push(revision.clone());
                }
            }

            let new_waits = build_change_set(new_waits, &mut coverage);
            let finishes = build_change_set(finishes, &mut coverage);
            let recoveries = build_change_set(recoveries, &mut coverage);
            let verification_gaps = build_change_set(verification_gaps, &mut coverage);
            let next = build_next_cursor(current, &normalized, Some(&cursor), &mut coverage);
            DecisionDelta {
                coverage,
                new_waits,
                finishes,
                recoveries,
                verification_gaps,
                next_cursor: Some(next),
            }
        }
    }
}

struct NormalizedRevisions {
    new_waits: BTreeMap<ExceptionCandidateId, DecisionRevision<ExceptionCandidateId>>,
    finishes: BTreeMap<ExceptionCandidateId, DecisionRevision<ExceptionCandidateId>>,
    recoveries: BTreeMap<RecoveryIdentity, DecisionRevision<RecoveryIdentity>>,
    verification_gaps: BTreeMap<VerificationGapIdentity, DecisionRevision<VerificationGapIdentity>>,
}

fn consolidate_revisions<T: Clone + Ord>(
    revisions: &[DecisionRevision<T>],
    valid: fn(&T) -> bool,
    current_sequence: u64,
    ignored: &mut usize,
) -> BTreeMap<T, DecisionRevision<T>> {
    let mut consolidated: BTreeMap<T, DecisionRevision<T>> = BTreeMap::new();
    for revision in revisions {
        if revision.stable_sequence == 0
            || revision.stable_sequence > current_sequence
            || !valid(&revision.identity)
        {
            *ignored += 1;
            continue;
        }
        match consolidated.get_mut(&revision.identity) {
            Some(existing) => {
                if (revision.revision, revision.stable_sequence)
                    > (existing.revision, existing.stable_sequence)
                {
                    *existing = revision.clone();
                }
            }
            None => {
                consolidated.insert(revision.identity.clone(), revision.clone());
            }
        }
    }
    consolidated
}

fn is_new_revision<T>(
    seen: &BTreeMap<DecisionCursorIdentity, u64>,
    identity: &DecisionCursorIdentity,
    revision: &DecisionRevision<T>,
    cursor_sequence: u64,
) -> bool {
    match seen.get(identity) {
        Some(acknowledged) => revision.revision > *acknowledged,
        None => revision.stable_sequence > cursor_sequence,
    }
}

fn build_change_set<T: Clone + Ord>(
    mut entries: Vec<DecisionRevision<T>>,
    coverage: &mut DecisionDeltaCoverage,
) -> DecisionChangeSet<T> {
    entries.sort_by(|left, right| {
        left.stable_sequence
            .cmp(&right.stable_sequence)
            .then_with(|| left.revision.cmp(&right.revision))
            .then_with(|| left.identity.cmp(&right.identity))
    });
    let count = entries.len();
    let truncated = count > MAX_DECISION_DELTA_GROUP_ENTRIES;
    if truncated {
        entries.truncate(MAX_DECISION_DELTA_GROUP_ENTRIES);
        coverage.entries_truncated = true;
        push_reason(
            &mut coverage.reasons,
            DecisionDeltaReason::GroupEntryLimitReached,
        );
    }
    DecisionChangeSet {
        count,
        entries,
        truncated,
    }
}

fn build_next_cursor(
    current: &DecisionCurrentState,
    normalized: &NormalizedRevisions,
    prior: Option<&DecisionCursor>,
    coverage: &mut DecisionDeltaCoverage,
) -> DecisionCursor {
    let mut revisions: BTreeMap<DecisionCursorIdentity, DecisionCursorRevision> = BTreeMap::new();
    if let Some(prior) = prior {
        for entry in &prior.revisions {
            revisions.insert(entry.identity.clone(), entry.clone());
        }
    }
    let mut insert = |group: DecisionChangeGroup,
                      identity: DecisionCursorIdentity,
                      revision: u64,
                      stable_sequence: u64| {
        let entry = DecisionCursorRevision {
            group,
            identity: identity.clone(),
            revision,
            stable_sequence,
        };
        match revisions.get(&identity) {
            Some(existing)
                if (existing.revision, existing.stable_sequence) >= (revision, stable_sequence) => {
            }
            _ => {
                revisions.insert(identity, entry);
            }
        }
    };
    for (identity, revision) in &normalized.new_waits {
        insert(
            DecisionChangeGroup::NewWaits,
            DecisionCursorIdentity::NewWait(identity.clone()),
            revision.revision,
            revision.stable_sequence,
        );
    }
    for (identity, revision) in &normalized.finishes {
        insert(
            DecisionChangeGroup::Finishes,
            DecisionCursorIdentity::Finish(identity.clone()),
            revision.revision,
            revision.stable_sequence,
        );
    }
    for (identity, revision) in &normalized.recoveries {
        insert(
            DecisionChangeGroup::Recoveries,
            DecisionCursorIdentity::Recovery(identity.clone()),
            revision.revision,
            revision.stable_sequence,
        );
    }
    for (identity, revision) in &normalized.verification_gaps {
        insert(
            DecisionChangeGroup::VerificationGaps,
            DecisionCursorIdentity::VerificationGap(identity.clone()),
            revision.revision,
            revision.stable_sequence,
        );
    }

    let mut ordered: Vec<DecisionCursorRevision> = revisions.into_values().collect();
    ordered.sort_by(|left, right| {
        right
            .stable_sequence
            .cmp(&left.stable_sequence)
            .then_with(|| right.revision.cmp(&left.revision))
            .then_with(|| left.identity.cmp(&right.identity))
    });
    if ordered.len() > MAX_DECISION_CURSOR_REVISIONS {
        ordered.truncate(MAX_DECISION_CURSOR_REVISIONS);
        coverage.cursor_revisions_truncated = true;
        push_reason(
            &mut coverage.reasons,
            DecisionDeltaReason::CursorRevisionLimitReached,
        );
    }
    ordered.sort_by(|left, right| left.identity.cmp(&right.identity));
    DecisionCursor {
        history_identity: current.history_identity.clone(),
        snapshot_id: current.snapshot_id,
        sequence: current.snapshot_id.watermark(),
        revisions: ordered,
    }
}

fn empty_delta(
    coverage: DecisionDeltaCoverage,
    next_cursor: Option<DecisionCursor>,
) -> DecisionDelta {
    DecisionDelta {
        coverage,
        new_waits: DecisionChangeSet::default(),
        finishes: DecisionChangeSet::default(),
        recoveries: DecisionChangeSet::default(),
        verification_gaps: DecisionChangeSet::default(),
        next_cursor,
    }
}

fn push_reason(reasons: &mut Vec<DecisionDeltaReason>, reason: DecisionDeltaReason) {
    if !reasons.contains(&reason) && reasons.len() < MAX_DECISION_DELTA_REASONS {
        reasons.push(reason);
    }
}

fn valid_history_identity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_DECISION_HISTORY_IDENTITY_BYTES
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        && !value.contains("..")
}

fn valid_required_part(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_DECISION_IDENTITY_PART_BYTES
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

fn valid_event_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_DECISION_EVENT_ID_BYTES
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

fn valid_outcome_scope(scope: &OutcomeScopeKey) -> bool {
    !scope.source_id.as_str().is_empty()
        && valid_required_part(&scope.session_id)
        && scope.worker_id.as_deref().is_none_or(valid_required_part)
        && scope.turn_id.as_deref().is_none_or(valid_required_part)
}

fn valid_exception_candidate_id(id: &ExceptionCandidateId) -> bool {
    if id.kind.category() != id.category || id.scope.source_id.as_str().is_empty() {
        return false;
    }
    if id
        .scope
        .session_id
        .as_deref()
        .is_some_and(|part| !valid_required_part(part))
        || id
            .scope
            .worker_id
            .as_deref()
            .is_some_and(|part| !valid_required_part(part))
        || id
            .scope
            .turn_id
            .as_deref()
            .is_some_and(|part| !valid_required_part(part))
    {
        return false;
    }
    match &id.anchor {
        ExceptionIdentityAnchor::Fact { event_id, .. } => {
            id.scope.session_id.is_some() && valid_event_id(event_id)
        }
        ExceptionIdentityAnchor::Coverage => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReadIncarnation;
    use crate::exception_candidates::{
        ExceptionCategory, ExceptionIdentityAnchor, ExceptionKind, ExceptionScope,
    };
    use crate::work_summary::FactRef;

    const HISTORY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HISTORY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const INCARNATION_A: &str = "01111111111111111111111111111111";
    const INCARNATION_B: &str = "02222222222222222222222222222222";

    fn source() -> ExtensionId {
        ExtensionId::parse("harness.synthetic").unwrap()
    }

    fn snapshot(watermark: u64, incarnation: &str) -> ReadSnapshot {
        ReadSnapshot::new(
            watermark,
            Some(incarnation.parse::<ReadIncarnation>().unwrap()),
        )
    }

    fn scope(session: &str) -> OutcomeScopeKey {
        OutcomeScopeKey {
            source_id: source(),
            session_id: session.into(),
            worker_id: None,
            turn_id: Some("turn-a".into()),
        }
    }

    fn exception_id(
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
        observed_at_unix_ns: Option<u64>,
    ) -> DecisionRevision<ExceptionCandidateId> {
        DecisionRevision::new(
            exception_id(ExceptionKind::PendingRequest, session, event_id, revision),
            stable_sequence,
            u64::from(revision),
            observed_at_unix_ns,
        )
    }

    fn finish(
        stable_sequence: u64,
        session: &str,
        event_id: &str,
        revision: u32,
        observed_at_unix_ns: Option<u64>,
    ) -> DecisionRevision<ExceptionCandidateId> {
        DecisionRevision::new(
            exception_id(ExceptionKind::AgentCompleted, session, event_id, revision),
            stable_sequence,
            u64::from(revision),
            observed_at_unix_ns,
        )
    }

    fn recovery_fact(session: &str, event_id: &str, revision: u32) -> FactRef {
        FactRef {
            source_id: source(),
            session_id: Some(session.into()),
            worker_id: None,
            turn_id: Some("turn-a".into()),
            operation_id: Some("op-retry".into()),
            event_id: event_id.into(),
            revision,
            observed_at_unix_ns: Some(10),
            snapshot_id: None,
        }
    }

    fn recovery(
        stable_sequence: u64,
        session: &str,
        event_id: &str,
        revision: u32,
        observed_at_unix_ns: Option<u64>,
    ) -> DecisionRevision<RecoveryIdentity> {
        let fact = recovery_fact(session, event_id, revision);
        let identity =
            RecoveryIdentity::from_fact(&fact, Some("op-retry".into())).expect("exact scope");
        DecisionRevision::new(
            identity,
            stable_sequence,
            u64::from(revision),
            observed_at_unix_ns,
        )
    }

    fn gap(
        stable_sequence: u64,
        session: &str,
        check: &str,
        verdict: RevisionVerdict,
        gap: Option<RevisionEvidenceGap>,
        revision: u64,
        observed_at_unix_ns: Option<u64>,
    ) -> DecisionRevision<VerificationGapIdentity> {
        let scope = scope(session);
        let identity = VerificationGapIdentity::new(
            scope.clone(),
            Some(CheckScopeKey {
                scope,
                check: check.into(),
            }),
            verdict,
            gap,
        );
        DecisionRevision::new(identity, stable_sequence, revision, observed_at_unix_ns)
    }

    fn state(
        history_identity: &str,
        watermark: u64,
        incarnation: &str,
        coverage: DecisionSnapshotCoverage,
        revisions: DecisionRevisions,
    ) -> DecisionCurrentState {
        DecisionCurrentState {
            history_identity: history_identity.into(),
            snapshot_id: snapshot(watermark, incarnation),
            coverage,
            revisions,
        }
    }

    fn baseline(cursor: DecisionCursorInput, current: &DecisionCurrentState) -> DecisionDelta {
        compute_decision_delta(cursor, current)
    }

    #[test]
    fn first_visit_has_no_fabricated_backlog() {
        let revisions = DecisionRevisions {
            new_waits: vec![wait(3, "session-a", "request-1", 0, Some(30))],
            finishes: vec![finish(5, "session-b", "done-1", 0, Some(50))],
            recoveries: vec![recovery(6, "session-c", "retry-1", 0, Some(60))],
            verification_gaps: vec![gap(
                7,
                "session-d",
                "test",
                RevisionVerdict::RevisionOrCoverageUnknown,
                Some(RevisionEvidenceGap::MissingExactLink),
                0,
                Some(70),
            )],
        };
        let current = state(
            HISTORY_A,
            10,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            revisions,
        );
        let first = baseline(DecisionCursorInput::FirstVisit, &current);
        assert_eq!(first.coverage.status, DecisionDeltaStatus::FirstVisit);
        assert!(first.coverage.is_complete());
        assert_eq!(first.total_count(), 0);
        assert!(first.new_waits.is_empty());
        assert!(first.finishes.is_empty());
        assert!(first.recoveries.is_empty());
        assert!(first.verification_gaps.is_empty());
        let cursor = first.next_cursor.expect("baseline cursor");
        assert_eq!(cursor.sequence, 10);
        assert_eq!(cursor.revisions.len(), 4);
        assert!(cursor.is_valid());

        // Reading the same state again from the baseline cursor is empty.
        let replay = batch_continue(cursor.clone(), &current);
        assert_eq!(replay.coverage.status, DecisionDeltaStatus::Continuing);
        assert_eq!(replay.total_count(), 0);

        // Only a genuinely newer admission appears after the first visit.
        let mut next_state = current.clone();
        next_state.snapshot_id = snapshot(11, INCARNATION_A);
        next_state.revisions.new_waits = vec![wait(11, "session-a", "request-2", 0, Some(110))];
        let delta = batch_continue(cursor, &next_state);
        assert_eq!(delta.new_waits.count, 1);
        assert_eq!(
            delta.new_waits.entries[0].identity.kind,
            ExceptionKind::PendingRequest
        );
        assert_eq!(delta.total_count(), 1);
    }

    fn batch_continue(cursor: DecisionCursor, current: &DecisionCurrentState) -> DecisionDelta {
        compute_decision_delta(DecisionCursorInput::Trusted(cursor), current)
    }

    #[test]
    fn late_arrivals_and_clock_skew_follow_stable_sequence() {
        let initial = state(
            HISTORY_A,
            10,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                new_waits: vec![wait(5, "session-a", "old-seen", 0, Some(1_000))],
                ..DecisionRevisions::default()
            },
        );
        let first = baseline(DecisionCursorInput::FirstVisit, &initial);
        let cursor = first.next_cursor.expect("baseline");

        // Current snapshot advanced to sequence 13.
        // - late-seen arrives with a recorded time older than the prior item;
        // - future-time was admitted before the cursor despite a huge time;
        // - a correction of the seen wait has a backwards recorded time.
        let current = state(
            HISTORY_A,
            13,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                new_waits: vec![
                    wait(11, "session-a", "late-seen", 0, Some(50)),
                    wait(9, "session-b", "future-time-old", 0, Some(999_999)),
                    DecisionRevision::new(
                        exception_id(ExceptionKind::PendingRequest, "session-a", "old-seen", 1),
                        12,
                        1,
                        Some(10),
                    ),
                ],
                finishes: vec![finish(13, "session-c", "late-finish", 0, Some(25))],
                ..DecisionRevisions::default()
            },
        );
        let delta = batch_continue(cursor, &current);
        assert_eq!(delta.coverage.status, DecisionDeltaStatus::Continuing);
        let wait_ids: Vec<_> = delta
            .new_waits
            .identities()
            .map(|id| match &id.anchor {
                ExceptionIdentityAnchor::Fact { event_id, .. } => event_id.as_str(),
                ExceptionIdentityAnchor::Coverage => "<coverage>",
            })
            .collect();
        assert_eq!(wait_ids, ["late-seen", "old-seen"]);
        assert!(
            !wait_ids.contains(&"future-time-old"),
            "timestamp alone must not make an old sequence new"
        );
        assert_eq!(delta.finishes.count, 1);
        assert_eq!(
            match &delta.finishes.entries[0].identity.anchor {
                ExceptionIdentityAnchor::Fact { event_id, .. } => event_id.as_str(),
                _ => "",
            },
            "late-finish"
        );
        // Ordering is by stable sequence, not recorded time.
        assert!(delta.new_waits.entries.iter().all(|entry| {
            entry.observed_at_unix_ns.is_none_or(|time| time < 1_000) || entry.revision > 0
        }));
    }

    #[test]
    fn repeated_reads_and_replay_do_not_duplicate_changes() {
        let initial = state(
            HISTORY_A,
            10,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions::default(),
        );
        let cursor = baseline(DecisionCursorInput::FirstVisit, &initial)
            .next_cursor
            .unwrap();

        let duplicate_wait = wait(12, "session-a", "request-1", 0, Some(100));
        let current = state(
            HISTORY_A,
            15,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                new_waits: vec![
                    duplicate_wait.clone(),
                    duplicate_wait.clone(),
                    wait(14, "session-b", "request-2", 0, Some(140)),
                ],
                ..DecisionRevisions::default()
            },
        );
        let first_read = batch_continue(cursor.clone(), &current);
        let second_read = batch_continue(cursor.clone(), &current);
        assert_eq!(
            first_read, second_read,
            "repeated reads are pure and stable"
        );
        assert_eq!(first_read.new_waits.count, 2);
        assert_eq!(first_read.new_waits.entries.len(), 2);
        assert_eq!(first_read.total_count(), 2);

        let next = first_read.next_cursor.clone().expect("next baseline");
        let replay_with_next = batch_continue(next.clone(), &current);
        assert_eq!(replay_with_next.total_count(), 0);
        assert_eq!(
            replay_with_next.coverage.status,
            DecisionDeltaStatus::Continuing
        );

        // A re-admission of an acknowledged identity/revision at a higher
        // sequence must not duplicate the change.
        let mut replayed = current.clone();
        replayed.snapshot_id = snapshot(16, INCARNATION_A);
        replayed.revisions.new_waits = vec![wait(16, "session-a", "request-1", 0, Some(160))];
        let delta = batch_continue(next, &replayed);
        assert_eq!(
            delta.total_count(),
            0,
            "an acknowledged identity/revision replayed at a new sequence is not new"
        );
    }

    #[test]
    fn expired_cursor_fails_closed_then_rebaselines() {
        let current = state(
            HISTORY_A,
            20,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                new_waits: vec![wait(18, "session-a", "request-1", 0, Some(180))],
                finishes: vec![finish(19, "session-b", "done-1", 0, Some(190))],
                ..DecisionRevisions::default()
            },
        );
        let expired = baseline(DecisionCursorInput::Expired, &current);
        assert_eq!(expired.coverage.status, DecisionDeltaStatus::CursorExpired);
        assert!(expired.coverage.is_partial());
        assert!(
            expired
                .coverage
                .has_reason(DecisionDeltaReason::CursorExpired)
        );
        assert_eq!(expired.total_count(), 0);
        assert!(expired.new_waits.is_empty());
        assert!(expired.finishes.is_empty());

        let rebaseline = expired.next_cursor.expect("rebased cursor");
        assert!(rebaseline.is_valid());
        let after = batch_continue(rebaseline.clone(), &current);
        assert_eq!(after.total_count(), 0);

        let mut later = current.clone();
        later.snapshot_id = snapshot(21, INCARNATION_A);
        later.revisions.new_waits = vec![wait(21, "session-a", "request-2", 0, Some(210))];
        let delta = batch_continue(rebaseline, &later);
        assert_eq!(delta.new_waits.count, 1);
    }

    #[test]
    fn partial_history_reports_visible_changes_without_inventing_recoveries() {
        let initial = state(
            HISTORY_A,
            12,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                finishes: vec![finish(4, "session-old", "old-failure", 0, Some(40))],
                ..DecisionRevisions::default()
            },
        );
        let cursor = baseline(DecisionCursorInput::FirstVisit, &initial)
            .next_cursor
            .unwrap();

        let current = state(
            HISTORY_A,
            20,
            INCARNATION_A,
            DecisionSnapshotCoverage {
                page_truncated: true,
                collection_truncated: true,
                history_partial: true,
                retained_floor_sequence: Some(15),
            },
            DecisionRevisions {
                // Old item is still visible but not new.
                finishes: vec![finish(4, "session-old", "old-failure", 0, Some(40))],
                new_waits: vec![wait(18, "session-new", "late-wait", 0, Some(180))],
                recoveries: Vec::new(),
                verification_gaps: Vec::new(),
            },
        );
        let delta = batch_continue(cursor, &current);
        assert_eq!(delta.coverage.status, DecisionDeltaStatus::Continuing);
        assert!(delta.coverage.is_partial());
        assert!(delta.coverage.page_truncated);
        assert!(delta.coverage.collection_truncated);
        assert!(delta.coverage.history_partial);
        assert!(
            delta
                .coverage
                .has_reason(DecisionDeltaReason::PartialCurrentPage)
        );
        assert!(
            delta
                .coverage
                .has_reason(DecisionDeltaReason::PartialCollection)
        );
        assert!(
            delta
                .coverage
                .has_reason(DecisionDeltaReason::PartialRetainedHistory)
        );
        assert_eq!(delta.new_waits.count, 1);
        assert_eq!(delta.finishes.count, 0);
        assert_eq!(
            delta.recoveries.count, 0,
            "missing history must not be treated as a recovery"
        );
    }

    #[test]
    fn cursor_invalidation_covers_branch_restore_and_regression() {
        let initial = state(
            HISTORY_A,
            10,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions::default(),
        );
        let cursor = baseline(DecisionCursorInput::FirstVisit, &initial)
            .next_cursor
            .unwrap();

        let current = state(
            HISTORY_A,
            12,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                new_waits: vec![wait(12, "session-a", "request-1", 0, Some(120))],
                ..DecisionRevisions::default()
            },
        );
        let branch = batch_continue(
            cursor.clone(),
            &state(
                HISTORY_B,
                12,
                INCARNATION_A,
                DecisionSnapshotCoverage::default(),
                current.revisions.clone(),
            ),
        );
        assert_eq!(
            branch.coverage.status,
            DecisionDeltaStatus::CursorInvalidated
        );
        assert!(
            branch
                .coverage
                .has_reason(DecisionDeltaReason::HistoryIdentityChanged)
        );
        assert_eq!(branch.total_count(), 0);

        let restored = batch_continue(
            cursor.clone(),
            &state(
                HISTORY_A,
                12,
                INCARNATION_B,
                DecisionSnapshotCoverage::default(),
                current.revisions.clone(),
            ),
        );
        assert_eq!(
            restored.coverage.status,
            DecisionDeltaStatus::CursorInvalidated
        );
        assert!(
            restored
                .coverage
                .has_reason(DecisionDeltaReason::ReadIncarnationChanged)
        );
        assert_eq!(restored.total_count(), 0);

        let regressed = batch_continue(
            cursor.clone(),
            &state(
                HISTORY_A,
                9,
                INCARNATION_A,
                DecisionSnapshotCoverage::default(),
                current.revisions.clone(),
            ),
        );
        assert_eq!(
            regressed.coverage.status,
            DecisionDeltaStatus::CursorInvalidated
        );
        assert!(
            regressed
                .coverage
                .has_reason(DecisionDeltaReason::SnapshotWatermarkRegressed)
        );
        assert_eq!(regressed.total_count(), 0);
    }

    #[test]
    fn invalid_cursor_and_invalid_revisions_fail_closed() {
        let current = state(
            HISTORY_A,
            10,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                new_waits: vec![
                    wait(11, "session-a", "above-snapshot", 0, Some(110)),
                    wait(0, "session-a", "zero-sequence", 0, Some(0)),
                    wait(9, "session-a", "valid-new", 0, Some(90)),
                ],
                ..DecisionRevisions::default()
            },
        );
        let first = baseline(DecisionCursorInput::FirstVisit, &current);
        // Two invalid items were ignored (sequence above snapshot and zero).
        assert_eq!(first.coverage.ignored_revisions, 2);
        assert!(
            first
                .coverage
                .has_reason(DecisionDeltaReason::InvalidRevisionIgnored)
        );
        assert!(first.coverage.is_partial());
        assert_eq!(first.total_count(), 0);

        let mut invalid_cursor =
            DecisionCursor::new(HISTORY_A, snapshot(10, INCARNATION_A), 10).unwrap();
        // A cursor with a sequence above its snapshot watermark is untrusted.
        invalid_cursor.sequence = 11;
        let result = compute_decision_delta(DecisionCursorInput::Trusted(invalid_cursor), &current);
        assert_eq!(result.coverage.status, DecisionDeltaStatus::CursorInvalid);
        assert!(
            result
                .coverage
                .has_reason(DecisionDeltaReason::CursorInvalid)
        );
        assert_eq!(result.total_count(), 0);

        let oversized = DecisionCursor::new(
            "h".repeat(MAX_DECISION_HISTORY_IDENTITY_BYTES + 1),
            snapshot(10, INCARNATION_A),
            10,
        );
        assert!(oversized.is_err());

        let invalid_view = state(
            "",
            10,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions::default(),
        );
        let invalid = baseline(DecisionCursorInput::FirstVisit, &invalid_view);
        assert_eq!(
            invalid.coverage.status,
            DecisionDeltaStatus::InvalidCurrentView
        );
        assert!(invalid.next_cursor.is_none());
    }

    #[test]
    fn groups_supply_counts_and_bounded_inspectable_identities() {
        let initial = state(
            HISTORY_A,
            1,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions::default(),
        );
        let cursor = baseline(DecisionCursorInput::FirstVisit, &initial)
            .next_cursor
            .unwrap();
        let total_new = MAX_DECISION_DELTA_GROUP_ENTRIES + 5;
        let mut new_waits = Vec::new();
        let mut finishes = Vec::new();
        let mut recoveries = Vec::new();
        let mut verification_gaps = Vec::new();
        for index in 0..total_new {
            let sequence = 10 + index as u64;
            new_waits.push(wait(
                sequence,
                "session-w",
                &format!("wait-{index}"),
                0,
                Some(sequence),
            ));
            finishes.push(finish(
                sequence,
                "session-f",
                &format!("finish-{index}"),
                0,
                Some(sequence),
            ));
            recoveries.push(recovery(
                sequence,
                "session-r",
                &format!("recover-{index}"),
                0,
                Some(sequence),
            ));
            verification_gaps.push(gap(
                sequence,
                &format!("session-g-{index}"),
                "test",
                RevisionVerdict::RevisionOrCoverageUnknown,
                Some(RevisionEvidenceGap::MissingExactLink),
                index as u64,
                Some(sequence),
            ));
        }
        let current = state(
            HISTORY_A,
            200,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                new_waits,
                finishes,
                recoveries,
                verification_gaps,
            },
        );
        let delta = batch_continue(cursor, &current);
        for group in [
            DecisionChangeGroup::NewWaits,
            DecisionChangeGroup::Finishes,
            DecisionChangeGroup::Recoveries,
            DecisionChangeGroup::VerificationGaps,
        ] {
            assert_eq!(delta.group_count(group), total_new);
        }
        assert!(delta.new_waits.truncated);
        assert_eq!(
            delta.new_waits.entries.len(),
            MAX_DECISION_DELTA_GROUP_ENTRIES
        );
        assert!(delta.finishes.truncated);
        assert_eq!(
            delta.finishes.entries.len(),
            MAX_DECISION_DELTA_GROUP_ENTRIES
        );
        assert!(delta.recoveries.truncated);
        assert_eq!(
            delta.recoveries.entries.len(),
            MAX_DECISION_DELTA_GROUP_ENTRIES
        );
        assert!(delta.verification_gaps.truncated);
        assert_eq!(
            delta.verification_gaps.entries.len(),
            MAX_DECISION_DELTA_GROUP_ENTRIES
        );
        assert!(delta.coverage.entries_truncated);
        assert!(
            delta
                .coverage
                .has_reason(DecisionDeltaReason::GroupEntryLimitReached)
        );
        assert_eq!(delta.new_waits.entries[0].stable_sequence, 10);
        assert_eq!(
            delta.verification_gaps.entries[0].identity.verdict,
            RevisionVerdict::RevisionOrCoverageUnknown
        );
        assert_eq!(
            delta.recoveries.entries[0].identity.fact.event_id,
            "recover-0"
        );
    }

    #[test]
    fn revision_correction_on_same_identity_is_reported_once() {
        let gap_identity = VerificationGapIdentity::new(
            scope("session-g"),
            None,
            RevisionVerdict::RevisionOrCoverageUnknown,
            Some(RevisionEvidenceGap::MissingExactLink),
        );
        let initial = state(
            HISTORY_A,
            10,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                verification_gaps: vec![DecisionRevision::new(
                    gap_identity.clone(),
                    8,
                    1,
                    Some(80),
                )],
                ..DecisionRevisions::default()
            },
        );
        let cursor = baseline(DecisionCursorInput::FirstVisit, &initial)
            .next_cursor
            .unwrap();
        let current = state(
            HISTORY_A,
            12,
            INCARNATION_A,
            DecisionSnapshotCoverage::default(),
            DecisionRevisions {
                verification_gaps: vec![
                    DecisionRevision::new(gap_identity.clone(), 8, 1, Some(80)),
                    DecisionRevision::new(gap_identity, 4, 2, Some(40)),
                ],
                ..DecisionRevisions::default()
            },
        );
        let delta = batch_continue(cursor, &current);
        assert_eq!(delta.verification_gaps.count, 1);
        assert_eq!(delta.verification_gaps.entries[0].revision, 2);
        assert_eq!(
            delta.verification_gaps.entries[0].observed_at_unix_ns,
            Some(40)
        );
    }

    #[test]
    fn bounded_cursor_rejects_duplicate_or_newer_than_sequence_revisions() {
        let identity = DecisionCursorIdentity::NewWait(exception_id(
            ExceptionKind::PendingRequest,
            "session-a",
            "request-1",
            0,
        ));
        let cursor = DecisionCursor::new(HISTORY_A, snapshot(10, INCARNATION_A), 10).unwrap();
        let duplicate = DecisionCursorRevision {
            group: DecisionChangeGroup::NewWaits,
            identity: identity.clone(),
            revision: 0,
            stable_sequence: 5,
        };
        assert!(
            cursor
                .clone()
                .with_revisions(vec![duplicate.clone(), duplicate])
                .is_err()
        );
        let newer = DecisionCursorRevision {
            group: DecisionChangeGroup::NewWaits,
            identity,
            revision: 0,
            stable_sequence: 11,
        };
        assert!(cursor.with_revisions(vec![newer]).is_err());
    }

    #[test]
    fn er_exception_candidate_constructor_preserves_exact_identity() {
        let candidate_id = exception_id(ExceptionKind::AgentFailed, "session-a", "outcome-1", 2);
        let candidate = ExceptionCandidate {
            id: candidate_id.clone(),
            category: ExceptionCategory::ReadyForReview,
            kind: ExceptionKind::AgentFailed,
            scope: ExceptionScope {
                source_id: source(),
                session_id: Some("session-a".into()),
                worker_id: None,
                turn_id: Some("turn-a".into()),
            },
            snapshot_id: None,
            observed_at_unix_ns: Some(123),
            evidence: Vec::new(),
            evidence_truncated: false,
            recorded_reason: crate::work_summary::SummaryValue::Unknown,
            coverage: crate::exception_candidates::ExceptionCandidateCoverage::Summary {
                state: crate::work_summary::CoverageState::Complete,
                page_truncated: false,
                collection_truncated: false,
                reasons: Vec::new(),
            },
            detail: crate::exception_candidates::ExceptionDetail::Lifecycle {
                state: crate::work_summary::OutcomeState::Failed,
            },
        };
        let revision = DecisionRevision::from_exception_candidate(&candidate, 42);
        assert_eq!(revision.identity, candidate_id);
        assert_eq!(revision.stable_sequence, 42);
        assert_eq!(revision.revision, 2);
        assert_eq!(revision.observed_at_unix_ns, Some(123));
    }
}
