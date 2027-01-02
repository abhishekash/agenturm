//! Provider-neutral reviewed acknowledgement and resurfacing semantics.
//!
//! Reviewed state is an operator acknowledgement of one exact recorded
//! evidence revision. It is deliberately separate from execution lifecycle
//! and outcome: acknowledging work never rewrites its recorded state, reason,
//! turn, worker or outcome presentation.
//!
//! A session's review mark is scoped to its source/session evidence receipt
//! version. Unrelated history commits do not invalidate the acknowledgement.
//! New evidence for the same session advances the receipt version and exposes
//! the exact source/session/worker/turn identity that resurfaced. A changed
//! outcome or failure is therefore reviewable again, while unchanged evidence
//! stays acknowledged across reloads and global snapshot changes.

use agenturm_kernel::ReadSnapshot;

use crate::{HomeReview, RecordedSession, ReviewVersion, WorkerOutcome};

/// Exact source/session/worker/turn identity of one recorded outcome.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ReviewIdentity {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
}

impl ReviewIdentity {
    /// Identity of the session row itself.
    pub fn from_session(session: &RecordedSession) -> Self {
        Self {
            source_id: session.harness_id.clone(),
            session_id: session.session_id.clone(),
            worker_id: session.worker_id.clone(),
            turn_id: session.turn_id.clone(),
        }
    }

    /// Exact turn identity from a review target or reviewable outcome.
    pub fn from_review_turn(review: &HomeReview) -> Self {
        Self {
            source_id: review.turn.harness_id.clone(),
            session_id: review.turn.session_id.clone(),
            worker_id: review.turn.worker_id.clone(),
            turn_id: Some(review.turn.turn_id.clone()),
        }
    }
}

/// Current outcome identity that would resurface. A current review target's
/// turn/worker wins over the session row's lifecycle fields because worker
/// failures and delegated turns carry their own exact identity.
pub fn outcome_identity(session: &RecordedSession) -> ReviewIdentity {
    if let Some(review) = session.home_evidence.review.as_deref()
        && review.turn.harness_id == session.harness_id
        && review.turn.session_id == session.session_id
        && review.turn.snapshot_id == session.snapshot_id
    {
        return ReviewIdentity::from_review_turn(review);
    }
    ReviewIdentity::from_session(session)
}

/// Reviewed state of one recorded row. Unknown stays distinct from explicitly
/// unreviewed when the review ledger could not be read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewState {
    Unknown,
    Unreviewed,
    Reviewed,
}

impl ReviewState {
    pub const fn is_known(self) -> bool {
        !matches!(self, Self::Unknown)
    }

    pub const fn is_reviewed(self) -> bool {
        matches!(self, Self::Reviewed)
    }
}

pub fn state(session: &RecordedSession) -> ReviewState {
    if !session.review_status_known {
        ReviewState::Unknown
    } else if session.reviewed {
        ReviewState::Reviewed
    } else {
        ReviewState::Unreviewed
    }
}

/// Exact evidence revision for one row. `snapshot_id` carries the read
/// provenance needed for persistence, but resurfacing compares the
/// session-scoped receipt version and identity so unrelated history commits
/// do not falsely resurface unchanged work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewRevision {
    pub identity: ReviewIdentity,
    pub version: ReviewVersion,
    pub snapshot_id: ReadSnapshot,
    pub history_identity: Option<String>,
}

pub fn revision(session: &RecordedSession) -> ReviewRevision {
    ReviewRevision {
        identity: outcome_identity(session),
        version: session.review_version,
        snapshot_id: session.snapshot_id,
        history_identity: session.history_identity.clone(),
    }
}

/// Whether two rows represent the same exact review evidence revision for the
/// same source/session/worker/turn. Global read snapshot changes alone do not
/// make evidence new.
pub fn same_evidence(left: &RecordedSession, right: &RecordedSession) -> bool {
    left.harness_id == right.harness_id
        && left.session_id == right.session_id
        && left.worker_id == right.worker_id
        && left.turn_id == right.turn_id
        && left.review_version == right.review_version
        && left.history_identity == right.history_identity
}

/// Whether a completed mark response still targets the exact row evidence.
/// A newer revision, turn, worker or history cannot be marked by an older
/// in-flight acknowledgement.
pub fn same_review_target(target: &RecordedSession, current: &RecordedSession) -> bool {
    same_evidence(target, current)
}

/// A session can be marked reviewed when it is unreviewed, has a valid
/// receipt version, and represents a reviewable recorded outcome. Active
/// work without a recorded terminal/failure outcome is not acknowledged.
pub fn can_mark_reviewed(session: &RecordedSession) -> bool {
    !session.reviewed
        && session.review_version.receipt_sequence > 0
        && session.review_version.retained_observations > 0
        && session.snapshot_id.watermark() >= session.review_version.receipt_sequence
        && (is_terminal_reviewable_state(session.state.as_deref())
            || session.home_evidence.review.is_some()
            || !session.worker_failures.is_empty())
}

/// Terminal recorded outcomes eligible for the classic To review filter.
pub fn is_terminal_reviewable_state(state: Option<&str>) -> bool {
    matches!(
        state,
        Some("completed" | "ended" | "failed" | "interrupted")
    )
}

/// Whether an unreviewed row belongs in To review. This preserves the classic
/// filter semantics: reviewed work stays visible in All/Finished and no longer
/// appears here until new evidence advances its revision.
pub fn needs_review(session: &RecordedSession) -> bool {
    session.review_status_known
        && !session.reviewed
        && is_terminal_reviewable_state(session.state.as_deref())
}

/// Apply an acknowledgement to the current row only when it still matches the
/// exact target evidence. Only the acknowledgement fields change; recorded
/// lifecycle, reason, worker failures, observed facts and home evidence stay
/// byte-for-byte unchanged.
pub fn mark_reviewed_if_current(target: &RecordedSession, current: &mut RecordedSession) -> bool {
    if !same_review_target(target, current) {
        return false;
    }
    current.reviewed = true;
    current.review_status_known = true;
    true
}

/// Execution-facing fields that marking reviewed must never alter.
pub fn execution_unchanged(before: &RecordedSession, after: &RecordedSession) -> bool {
    before.harness_id == after.harness_id
        && before.session_id == after.session_id
        && before.worker_id == after.worker_id
        && before.state == after.state
        && before.reason == after.reason
        && before.turn_id == after.turn_id
        && before.worker_failures == after.worker_failures
        && before.worker_failures_truncated == after.worker_failures_truncated
        && before.parent_session_id == after.parent_session_id
        && before.relationship_kind == after.relationship_kind
        && before.updated_at_unix_ns == after.updated_at_unix_ns
        && before.snapshot_id == after.snapshot_id
        && before.review_version == after.review_version
        && before.history_identity == after.history_identity
        && before.home_evidence == after.home_evidence
}

/// Why reviewed work resurfaced for attention.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResurfaceCause {
    NewFailure,
    NewInterruption,
    NewWorkerFailure,
    NewWorkerInterruption,
    NewCompletion,
    NewEvidence,
}

impl ResurfaceCause {
    pub const fn label(self) -> &'static str {
        match self {
            Self::NewFailure => "New recorded failure",
            Self::NewInterruption => "New recorded interruption",
            Self::NewWorkerFailure => "New delegated worker failure",
            Self::NewWorkerInterruption => "New delegated worker interruption",
            Self::NewCompletion => "New recorded outcome",
            Self::NewEvidence => "New recorded evidence",
        }
    }
}

/// One exact outcome that became unreviewed again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResurfacedReview {
    pub identity: ReviewIdentity,
    pub cause: ResurfaceCause,
    pub previous: ReviewRevision,
    pub current: ReviewRevision,
}

/// Whether evidence for the same recorded work changed and needs a fresh
/// acknowledgement. Unchanged revisions and rows already acknowledged at the
/// current revision do not resurface.
pub fn resurface(
    previous: &RecordedSession,
    current: &RecordedSession,
) -> Option<ResurfacedReview> {
    if previous.harness_id != current.harness_id
        || previous.session_id != current.session_id
        || !current.review_status_known
        || current.reviewed
        || same_evidence(previous, current)
    {
        return None;
    }
    let previous_revision = revision(previous);
    let current_revision = revision(current);
    Some(ResurfacedReview {
        identity: current_revision.identity.clone(),
        cause: resurface_cause(previous, current),
        previous: previous_revision,
        current: current_revision,
    })
}

/// Detect every row in a refreshed catalog that resurfaced for its exact
/// source/session/worker/turn identity.
pub fn resurface_catalog(
    previous: &[RecordedSession],
    current: &[RecordedSession],
) -> Vec<ResurfacedReview> {
    current
        .iter()
        .filter_map(|row| {
            // The durable review mark is scoped by source/session. Prefer an
            // exact worker match, but a changed worker/turn outcome under the
            // same review scope must still resurface against its new identity.
            let prior = previous
                .iter()
                .find(|prior| {
                    prior.harness_id == row.harness_id
                        && prior.session_id == row.session_id
                        && prior.worker_id == row.worker_id
                })
                .or_else(|| {
                    previous.iter().find(|prior| {
                        prior.harness_id == row.harness_id && prior.session_id == row.session_id
                    })
                })?;
            resurface(prior, row)
        })
        .collect()
}

fn resurface_cause(previous: &RecordedSession, current: &RecordedSession) -> ResurfaceCause {
    if let Some(cause) = new_worker_failure(previous, current) {
        return cause;
    }
    let previous_state = effective_state(previous);
    let current_state = effective_state(current);
    let identity_changed = outcome_identity(previous) != outcome_identity(current);
    let state_changed = previous_state != current_state;
    match current_state {
        Some("failed" | "error") => ResurfaceCause::NewFailure,
        Some("interrupted") => ResurfaceCause::NewInterruption,
        Some("completed" | "ended")
            if state_changed
                || identity_changed
                || previous.review_version != current.review_version =>
        {
            // A new completed turn or re-completed evidence after a prior
            // acknowledgement is a meaningful new outcome; a same-turn edit
            // or activity that merely advances evidence stays NewEvidence.
            if identity_changed || state_changed {
                ResurfaceCause::NewCompletion
            } else {
                ResurfaceCause::NewEvidence
            }
        }
        _ => ResurfaceCause::NewEvidence,
    }
}

fn effective_state(session: &RecordedSession) -> Option<&str> {
    session
        .home_evidence
        .review
        .as_deref()
        .and_then(|review| review.turn.lifecycle.as_ref())
        .map(|(state, _)| state.as_str())
        .or(session.state.as_deref())
}

fn new_worker_failure(
    previous: &RecordedSession,
    current: &RecordedSession,
) -> Option<ResurfaceCause> {
    let prior: Vec<(&str, Option<&str>, &str)> = previous
        .worker_failures
        .iter()
        .map(|failure| {
            (
                failure.worker_id.as_str(),
                failure.turn_id.as_deref(),
                failure.state.as_str(),
            )
        })
        .collect();
    for WorkerOutcome {
        worker_id,
        turn_id,
        state,
        ..
    } in &current.worker_failures
    {
        let key = (worker_id.as_str(), turn_id.as_deref(), state.as_str());
        if !prior.contains(&key) {
            return Some(if state == "interrupted" {
                ResurfaceCause::NewWorkerInterruption
            } else {
                ResurfaceCause::NewWorkerFailure
            });
        }
    }
    // A review target naming a different worker failure than the previously
    // reviewed target is also an exact worker/turn resurfacing.
    if let Some(review) = current.home_evidence.review.as_deref()
        && review.turn.worker_id.is_some()
        && review.turn.worker_id != current.worker_id
    {
        let reviewed = previous
            .home_evidence
            .review
            .as_deref()
            .map(ReviewIdentity::from_review_turn);
        let current_identity = ReviewIdentity::from_review_turn(review);
        if reviewed.as_ref() != Some(&current_identity)
            && let Some((state, _)) = review.turn.lifecycle.as_ref()
        {
            return Some(if state == "interrupted" {
                ResurfaceCause::NewWorkerInterruption
            } else if matches!(state.as_str(), "failed" | "error") {
                ResurfaceCause::NewWorkerFailure
            } else {
                ResurfaceCause::NewEvidence
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HomeEvidence, HomeReview, RecordedTurn, ReviewVersion, WorkerOutcome};

    const SOURCE: &str = "harness.synthetic-reviewed";
    const SESSION: &str = "reviewed-session";

    fn session(state: &str, turn: Option<&str>, version: u64, retained: u64) -> RecordedSession {
        RecordedSession {
            harness_id: SOURCE.into(),
            provider_display_name: Some("Synthetic".into()),
            session_id: SESSION.into(),
            worker_id: None,
            task_title: Some("Reviewed-state task".into()),
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 10,
            snapshot_id: ReadSnapshot::new(version.max(1), None),
            state: Some(state.into()),
            reason: None,
            turn_id: turn.map(str::to_owned),
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: ReviewVersion {
                receipt_sequence: version,
                retained_observations: retained,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: Some("history-reviewed".into()),
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        }
    }

    fn with_review(
        mut session: RecordedSession,
        state: &str,
        turn: &str,
        worker: Option<&str>,
        observed_at: u64,
    ) -> RecordedSession {
        session.home_evidence.review = Some(Box::new(HomeReview {
            turn: RecordedTurn {
                harness_id: SOURCE.into(),
                session_id: SESSION.into(),
                turn_id: turn.into(),
                worker_id: worker.map(str::to_owned),
                snapshot_id: session.snapshot_id,
                observed_at_unix_ns: observed_at,
                lifecycle: Some((state.into(), None)),
            },
            changed_at_unix_ns: observed_at,
            summary: Some("Synthetic recorded outcome".into()),
        }));
        session
    }

    #[test]
    fn review_state_is_distinct_from_execution_outcome_and_unknown_is_explicit() {
        let mut row = session("completed", Some("turn-1"), 7, 2);
        assert_eq!(state(&row), ReviewState::Unreviewed);
        assert!(needs_review(&row));
        assert!(can_mark_reviewed(&row));

        let target = row.clone();
        assert!(mark_reviewed_if_current(&target, &mut row));
        assert_eq!(state(&row), ReviewState::Reviewed);
        assert!(!needs_review(&row));
        assert!(!can_mark_reviewed(&row));
        assert!(execution_unchanged(&target, &row));
        assert_eq!(row.state.as_deref(), Some("completed"));
        assert_eq!(row.turn_id.as_deref(), Some("turn-1"));

        let mut unknown = session("completed", Some("turn-1"), 7, 2);
        unknown.review_status_known = false;
        assert_eq!(state(&unknown), ReviewState::Unknown);
        assert!(!needs_review(&unknown));
    }

    #[test]
    fn stale_mark_completion_cannot_acknowledge_newer_evidence_or_other_identity() {
        let target = session("failed", Some("turn-1"), 7, 2);
        let mut newer = target.clone();
        newer.review_version = ReviewVersion {
            receipt_sequence: 8,
            retained_observations: 3,
        };
        newer.turn_id = Some("turn-2".into());
        newer.state = Some("completed".into());
        assert!(!mark_reviewed_if_current(&target, &mut newer));
        assert!(!newer.reviewed);
        assert_eq!(state(&newer), ReviewState::Unreviewed);

        let mut other_worker = target.clone();
        other_worker.worker_id = Some("worker-b".into());
        assert!(!mark_reviewed_if_current(&target, &mut other_worker));
        assert!(!other_worker.reviewed);

        let mut other_history = target.clone();
        other_history.history_identity = Some("restored-history".into());
        assert!(!mark_reviewed_if_current(&target, &mut other_history));
    }

    #[test]
    fn unchanged_evidence_does_not_resurface_across_global_snapshot_changes() {
        let mut reviewed = session("completed", Some("turn-1"), 7, 2);
        reviewed.reviewed = true;
        let mut later_snapshot = reviewed.clone();
        later_snapshot.snapshot_id = ReadSnapshot::new(99, None);
        assert!(same_evidence(&reviewed, &later_snapshot));
        assert!(resurface(&reviewed, &later_snapshot).is_none());
        assert!(resurface_catalog(&[reviewed], &[later_snapshot]).is_empty());
    }

    #[test]
    fn new_failure_resurfaces_with_exact_turn_worker_identity_and_revision() {
        let mut reviewed = session("completed", Some("turn-1"), 7, 2);
        reviewed.reviewed = true;
        let mut failed = session("failed", Some("turn-2"), 8, 3);
        failed.snapshot_id = ReadSnapshot::new(8, None);
        failed.reason = Some("Synthetic failure reason".into());
        failed = with_review(failed, "failed", "turn-2", None, 20);

        let resurfaced = resurface(&reviewed, &failed).expect("new failure resurfaced");
        assert_eq!(resurfaced.cause, ResurfaceCause::NewFailure);
        assert_eq!(
            resurfaced.identity,
            ReviewIdentity {
                source_id: SOURCE.into(),
                session_id: SESSION.into(),
                worker_id: None,
                turn_id: Some("turn-2".into()),
            }
        );
        assert_eq!(resurfaced.previous.version.receipt_sequence, 7);
        assert_eq!(resurfaced.current.version.receipt_sequence, 8);
        assert_eq!(resurfaced.current.snapshot_id.watermark(), 8);
    }

    #[test]
    fn new_completion_and_new_evidence_resurface_distinctly() {
        let mut reviewed = session("completed", Some("turn-1"), 7, 2);
        reviewed.reviewed = true;
        let mut new_turn = session("completed", Some("turn-2"), 8, 3);
        new_turn = with_review(new_turn, "completed", "turn-2", None, 20);
        let resurfaced = resurface(&reviewed, &new_turn).expect("new completion resurfaced");
        assert_eq!(resurfaced.cause, ResurfaceCause::NewCompletion);
        assert_eq!(resurfaced.identity.turn_id.as_deref(), Some("turn-2"));

        let mut same_turn_evidence = session("completed", Some("turn-1"), 8, 3);
        same_turn_evidence = with_review(same_turn_evidence, "completed", "turn-1", None, 20);
        let resurfaced =
            resurface(&reviewed, &same_turn_evidence).expect("new evidence resurfaced");
        assert_eq!(resurfaced.cause, ResurfaceCause::NewEvidence);
        assert_eq!(resurfaced.identity.turn_id.as_deref(), Some("turn-1"));
    }

    #[test]
    fn new_worker_interruption_resurfaces_with_worker_and_turn_identity() {
        let mut reviewed = with_review(
            session("completed", Some("turn-1"), 7, 2),
            "completed",
            "turn-1",
            None,
            10,
        );
        reviewed.reviewed = true;
        let mut worker = session("running", Some("turn-1"), 8, 3);
        worker.worker_failures.push(WorkerOutcome {
            worker_id: "worker-1".into(),
            turn_id: Some("worker-turn-1".into()),
            state: "interrupted".into(),
            reason: Some("Synthetic stop".into()),
        });
        worker = with_review(worker, "interrupted", "worker-turn-1", Some("worker-1"), 20);
        let resurfaced = resurface(&reviewed, &worker).expect("worker interruption resurfaced");
        assert_eq!(resurfaced.cause, ResurfaceCause::NewWorkerInterruption);
        assert_eq!(
            resurfaced.identity,
            ReviewIdentity {
                source_id: SOURCE.into(),
                session_id: SESSION.into(),
                worker_id: Some("worker-1".into()),
                turn_id: Some("worker-turn-1".into()),
            }
        );
    }

    #[test]
    fn already_reviewed_current_revision_does_not_resurface() {
        let mut reviewed = session("completed", Some("turn-1"), 7, 2);
        reviewed.reviewed = true;
        let mut next = session("failed", Some("turn-2"), 8, 3);
        next.reviewed = true;
        assert!(resurface(&reviewed, &next).is_none());
    }
}
