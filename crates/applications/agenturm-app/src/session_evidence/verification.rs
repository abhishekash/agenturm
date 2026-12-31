//! Scoped check currency for one exact source/session/worker/turn.
//!
//! The shared kernel reducer supplies the scoped verification facts and turn
//! outcomes. This adapter tightens ordering for presentation: recorded times
//! must establish a strict order, so equal or missing times cannot let an
//! earlier pass verify a later edit. Turn completion is never treated as a
//! check result.

#![allow(dead_code)] // Registered by the orchestrator after the shared session_evidence module lands.

use std::collections::BTreeMap;

use agenturm_kernel::turn_lifecycle::TurnOutcome;
use agenturm_kernel::verification_outcome::{
    LatestCheckResult, OutcomeScopeKey, ScopedVerificationOutcome, VerificationOutcomeReduction,
    reduce_verification_outcomes,
};
use agenturm_kernel::work_summary::{CheckResult, VerificationStatus};
use agenturm_kernel::{Observation, ObservationKind, ReadSnapshot};

/// Reduce a bounded page into exact-scoped verification facts with explicit
/// ordering for check completion and later edits.
pub(crate) fn reduce(
    evidence: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> VerificationOutcomeReduction {
    let mut reduction = reduce_verification_outcomes(evidence, snapshot_id, page_truncated);
    let rows = latest_rows(evidence);
    for scope in &mut reduction.scopes {
        let scoped_rows: Vec<&Observation> = rows
            .iter()
            .copied()
            .filter(|row| OutcomeScopeKey::from_observation(row).as_ref() == Some(&scope.scope))
            .collect();
        let edit_times: Vec<u64> = scoped_rows
            .iter()
            .filter(|row| {
                matches!(
                    row.kind,
                    ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
                )
            })
            .map(|row| row.observed_at_unix_ns)
            .collect();
        for check in &mut scope.latest_checks {
            // The kernel already marks missing times (zero) as unknown. A
            // non-zero tie also fails to prove the check follows the edit.
            if check.result == CheckResult::Passed
                && !check.ordering_unknown
                && let Some(check_row) = scoped_rows.iter().find(|row| {
                    matches!(row.kind, ObservationKind::Check { .. })
                        && row.event_id == check.fact.event_id
                        && row.harness_id.as_str() == check.fact.source_id.as_str()
                        && row.revision == check.fact.revision
                })
                && check_row.observed_at_unix_ns != 0
                && edit_times.contains(&check_row.observed_at_unix_ns)
            {
                check.ordering_unknown = true;
            }
        }
        scope.verification_status = verification_status(&scope.latest_checks);
    }
    reduction
}

fn latest_rows<'a>(evidence: &[&'a Observation]) -> Vec<&'a Observation> {
    let mut latest: BTreeMap<(&str, &str), &'a Observation> = BTreeMap::new();
    for &row in evidence {
        let current = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }
    let mut rows: Vec<&Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|&row| {
        (
            row.observed_at_unix_ns,
            row.harness_id.as_str(),
            row.event_id.as_str(),
            row.revision,
        )
    });
    rows
}

/// Same precedence as the shared contract: failure, stale pass, unknown
/// pass/result, then a current pass. Completion alone stays unknown.
fn verification_status(checks: &[LatestCheckResult]) -> VerificationStatus {
    let mut failed = false;
    let mut stale = false;
    let mut unknown = false;
    let mut passed = false;
    for check in checks {
        match check.result {
            CheckResult::Failed => failed = true,
            CheckResult::Passed if check.stale => stale = true,
            CheckResult::Passed if check.ordering_unknown => unknown = true,
            CheckResult::Passed => passed = true,
            CheckResult::Unknown => unknown = true,
        }
    }
    if failed {
        VerificationStatus::Failed
    } else if stale {
        VerificationStatus::Stale
    } else if unknown {
        VerificationStatus::Unknown
    } else if passed {
        VerificationStatus::Passed
    } else {
        VerificationStatus::Unknown
    }
}

/// Reduce and return only the selected exact scope, preserving worker, turn
/// and check category boundaries.
pub(crate) fn for_scope(
    evidence: &[&Observation],
    scope: &OutcomeScopeKey,
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> Option<ScopedVerificationOutcome> {
    reduce(evidence, snapshot_id, page_truncated)
        .scope(scope)
        .cloned()
}

/// A passing check requires another run when a compatible later edit is
/// ordered after it, or when the recorded order cannot be established.
pub(crate) fn requires_rerun(check: &LatestCheckResult) -> bool {
    check.result == CheckResult::Passed && (check.stale || check.ordering_unknown)
}

/// Short decision label for the latest state of one scoped check.
pub(crate) fn check_state_label(check: &LatestCheckResult) -> &'static str {
    match check.result {
        CheckResult::Failed => "Failed",
        CheckResult::Unknown => "Result unknown",
        CheckResult::Passed if check.stale => "Stale · rerun required",
        CheckResult::Passed if check.ordering_unknown => "Ordering unknown · cannot verify",
        CheckResult::Passed => "Current pass",
    }
}

pub(crate) fn status_label(status: VerificationStatus) -> &'static str {
    match status {
        VerificationStatus::Passed => "Verified",
        VerificationStatus::Failed => "Check failed",
        VerificationStatus::Stale => "Check stale · rerun required",
        VerificationStatus::Unknown => "Unverified",
    }
}

/// Turn completion and check verification remain separate facts.
pub(crate) fn outcome_is_not_verification(outcome: Option<&TurnOutcome>) -> bool {
    outcome.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{ExtensionId, ObservationIdentity};

    fn event(
        id: &str,
        at: u64,
        scope: (&str, Option<&str>, &str),
        kind: ObservationKind,
    ) -> Observation {
        let mut identity = ObservationIdentity::session("session-a");
        identity.worker_id = scope.1.map(str::to_owned);
        identity.turn_id = Some(scope.2.into());
        Observation {
            harness_id: ExtensionId::parse(scope.0).unwrap(),
            event_id: id.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind,
        }
    }

    fn check(
        id: &str,
        at: u64,
        scope: (&str, Option<&str>, &str),
        category: &str,
        result: &str,
    ) -> Observation {
        event(
            id,
            at,
            scope,
            ObservationKind::Check {
                category: category.into(),
                result: result.into(),
            },
        )
    }

    fn edit(id: &str, at: u64, scope: (&str, Option<&str>, &str)) -> Observation {
        event(
            id,
            at,
            scope,
            ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                updated: 1,
                ..agenturm_kernel::FileEdit::default()
            }),
        )
    }

    fn completed(id: &str, at: u64, scope: (&str, Option<&str>, &str)) -> Observation {
        event(
            id,
            at,
            scope,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        )
    }

    fn key(scope: (&str, Option<&str>, &str)) -> OutcomeScopeKey {
        OutcomeScopeKey {
            source_id: ExtensionId::parse(scope.0).unwrap(),
            session_id: "session-a".into(),
            worker_id: scope.1.map(str::to_owned),
            turn_id: Some(scope.2.into()),
        }
    }

    fn verify(
        rows: &[Observation],
        scope: (&str, Option<&str>, &str),
    ) -> ScopedVerificationOutcome {
        let refs: Vec<&Observation> = rows.iter().collect();
        for_scope(&refs, &key(scope), Some(3.into()), false).expect("scope present")
    }

    #[test]
    fn fail_edit_pass_edit_requires_rerun_in_exact_scope() {
        let scope = ("harness.fixture", Some("worker-a"), "turn-a");
        let rows = vec![
            check("c1", 10, scope, "test", "failed"),
            edit("e1", 20, scope),
            check("c2", 30, scope, "test", "passed"),
            edit("e2", 40, scope),
        ];
        let verified = verify(&rows, scope);
        assert_eq!(verified.latest_checks.len(), 1);
        let latest = &verified.latest_checks[0];
        assert_eq!(latest.result, CheckResult::Passed);
        assert!(latest.stale);
        assert!(requires_rerun(latest));
        assert_eq!(latest.changes_after.len(), 1);
        assert_eq!(latest.changes_after[0].event_id, "e2");
        assert_eq!(verified.verification_status, VerificationStatus::Stale);
        assert_eq!(check_state_label(latest), "Stale · rerun required");
    }

    #[test]
    fn fail_edit_pass_edit_then_fresh_pass_is_current_verification() {
        let scope = ("harness.fixture", Some("worker-a"), "turn-a");
        let rows = vec![
            check("c1", 10, scope, "test", "failed"),
            edit("e1", 20, scope),
            check("c2", 30, scope, "test", "passed"),
            edit("e2", 40, scope),
            check("c3", 50, scope, "test", "passed"),
        ];
        let verified = verify(&rows, scope);
        let latest = &verified.latest_checks[0];
        assert_eq!(latest.result, CheckResult::Passed);
        assert!(!latest.stale);
        assert!(!latest.ordering_unknown);
        assert!(!requires_rerun(latest));
        assert!(latest.changes_after.is_empty());
        assert_eq!(verified.verification_status, VerificationStatus::Passed);
    }

    #[test]
    fn unknown_ordering_from_equal_or_missing_time_cannot_verify() {
        let scope = ("harness.fixture", Some("worker-a"), "turn-a");
        for (check_at, edit_at, label) in [(50, 50, "equal"), (0, 60, "missing check time")] {
            let rows = vec![
                edit("edit-a", edit_at, scope),
                check("check-a", check_at, scope, "test", "passed"),
            ];
            let verified = verify(&rows, scope);
            let latest = &verified.latest_checks[0];
            assert!(latest.ordering_unknown, "{label}");
            assert!(requires_rerun(latest), "{label}");
            assert_eq!(
                verified.verification_status,
                VerificationStatus::Unknown,
                "{label}"
            );
            assert_eq!(
                check_state_label(latest),
                "Ordering unknown · cannot verify"
            );
        }
    }

    #[test]
    fn completed_turn_without_check_stays_unverified() {
        let scope = ("harness.fixture", Some("worker-a"), "turn-a");
        let rows = vec![completed("end", 70, scope)];
        let verified = verify(&rows, scope);
        assert!(verified.latest_checks.is_empty());
        assert_eq!(verified.verification_status, VerificationStatus::Unknown);
        assert_eq!(status_label(verified.verification_status), "Unverified");
        assert!(verified.outcome.is_some());
        assert!(outcome_is_not_verification(verified.outcome.as_ref()));
    }

    #[test]
    fn sibling_worker_or_turn_pass_cannot_verify_selected_scope() {
        let selected = ("harness.fixture", Some("worker-a"), "turn-a");
        let sibling_worker = ("harness.fixture", Some("worker-b"), "turn-a");
        let sibling_turn = ("harness.fixture", Some("worker-a"), "turn-b");
        let rows = vec![
            check("failed", 10, selected, "test", "failed"),
            check("other-worker", 20, sibling_worker, "test", "passed"),
            check("other-turn", 30, sibling_turn, "test", "passed"),
            check("fresh-worker", 40, sibling_worker, "lint", "passed"),
        ];
        let verified = verify(&rows, selected);
        assert_eq!(verified.latest_checks.len(), 1);
        assert_eq!(verified.latest_checks[0].result, CheckResult::Failed);
        assert_eq!(verified.verification_status, VerificationStatus::Failed);
        let other_worker = verify(&rows, sibling_worker);
        assert_eq!(other_worker.latest_checks.len(), 2);
        assert_eq!(other_worker.verification_status, VerificationStatus::Passed);
        let other_turn = verify(&rows, sibling_turn);
        assert_eq!(other_turn.latest_checks.len(), 1);
        assert_eq!(other_turn.verification_status, VerificationStatus::Passed);
    }

    #[test]
    fn different_check_categories_keep_separate_freshness_flags() {
        let scope = ("harness.fixture", Some("worker-a"), "turn-a");
        let rows = vec![
            check("test-pass", 10, scope, "test", "passed"),
            edit("edit", 20, scope),
            check("lint-pass", 30, scope, "lint", "passed"),
        ];
        let verified = verify(&rows, scope);
        let test = verified
            .latest_checks
            .iter()
            .find(|check| check.key.check == "test")
            .unwrap();
        let lint = verified
            .latest_checks
            .iter()
            .find(|check| check.key.check == "lint")
            .unwrap();
        assert!(test.stale);
        assert!(!lint.stale);
        assert_eq!(verified.verification_status, VerificationStatus::Stale);
    }
}
