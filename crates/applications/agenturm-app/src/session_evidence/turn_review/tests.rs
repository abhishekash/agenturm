use super::*;
use agenturm_kernel::artifact_revision::{
    ArtifactRevisionLink, ArtifactRevisionObservation, ArtifactRevisionValue,
    ObservationArtifactRevisionOrigin,
};
use agenturm_kernel::{ExtensionId, FileChange, FileEdit, ObservationIdentity};

fn project(evidence: &[&Observation], partial: bool) -> Review {
    super::project(evidence, Coverage::for_page(true, partial))
}

fn event(at: u64, kind: ObservationKind) -> Observation {
    let mut identity = ObservationIdentity::session("session");
    identity.turn_id = Some("turn".into());
    Observation {
        harness_id: ExtensionId::parse("harness.fixture").unwrap(),
        event_id: format!("event-{at}"),
        revision: 0,
        identity,
        observed_at_unix_ns: at * 1_000_000_000,
        kind,
    }
}

fn check(at: u64, category: &str, result: &str, operation: Option<&str>) -> Observation {
    let mut row = event(
        at,
        ObservationKind::Check {
            category: category.into(),
            result: result.into(),
        },
    );
    row.identity.operation_id = operation.map(str::to_owned);
    row
}

fn completed(at: u64) -> Observation {
    event(
        at,
        ObservationKind::Lifecycle {
            state: "completed".into(),
            reason_code: None,
        },
    )
}

fn selected(review: &Review) -> &ReviewEntry {
    &review.entries[review.selected.unwrap()]
}

#[test]
fn prioritizes_a_private_file_change_after_a_pass_without_exposing_the_commitment() {
    let pass = check(1, "test", "passed", None);
    let digest = "a".repeat(64);
    let edit = event(
        2,
        ObservationKind::FileChange(FileChange {
            files: 1,
            digest: digest.clone(),
        }),
    );
    let end = completed(3);
    let review = project(&[&end, &edit, &pass], false);
    assert_eq!(
        review.summary,
        "Reported change after the test passed · No later check recorded in this scope."
    );
    assert_eq!(selected(&review).event_id, edit.event_id);
    assert_eq!(
        selected(&review).label,
        "1 reported target · write unverified"
    );
    assert_eq!(
        review
            .entries
            .iter()
            .map(|entry| entry.kind)
            .collect::<Vec<_>>(),
        ["Check", "File change", "Lifecycle"]
    );
    for entry in review.entries {
        assert!(!entry.label.contains(&digest));
        assert!(
            entry
                .metadata
                .iter()
                .all(|row| !row.value.contains(&digest))
        );
    }
}

#[test]
fn retry_keeps_both_events_but_only_unresolved_failures_affect_summary() {
    for (category, operations) in [("test", [None, None]), ("test", [Some("op"), Some("op")])] {
        let failure = check(1, category, "failed", operations[0]);
        let pass = check(2, category, "passed", operations[1]);
        let end = completed(3);
        let review = project(&[&end, &pass, &failure], false);
        assert_eq!(review.summary, format!("{category} passed"));
        assert!(review.entries[0].label.contains("failed"));
        assert_eq!(review.entries.len(), 3);
        assert_eq!(selected(&review).event_id, pass.event_id);
    }
}

#[test]
fn separate_check_categories_and_ambiguous_operations_do_not_erase_failures() {
    for (failed_category, passed_category, failed_op, passed_op) in [
        ("test", "build", Some("op"), Some("op")),
        ("test", "test", Some("op1"), Some("op2")),
        ("test", "lint", None, None),
    ] {
        let failed = check(1, failed_category, "failed", failed_op);
        let passed = check(2, passed_category, "passed", passed_op);
        let review = project(&[&failed, &passed], false);
        assert!(
            review.summary.ends_with("1 failed check"),
            "{}",
            review.summary
        );
    }

    let first = check(1, "test", "failed", None);
    let second = check(2, "test", "failed", None);
    let pass = check(3, "test", "passed", None);
    assert_eq!(
        project(&[&first, &second, &pass], false).summary,
        "test passed · 2 failed checks"
    );
}

#[test]
fn correction_wins_before_ordering_and_a_later_pass_covers_the_edit() {
    let stale_failure = check(4, "test", "failed", None);
    let corrected_pass = Observation {
        event_id: stale_failure.event_id.clone(),
        revision: 1,
        ..check(3, "test", "passed", None)
    };
    let earlier_pass = check(1, "test", "passed", None);
    let edit = event(
        2,
        ObservationKind::FileEdit(FileEdit {
            updated: 1,
            ..FileEdit::default()
        }),
    );
    let review = project(
        &[
            &corrected_pass,
            &stale_failure,
            &edit,
            &earlier_pass,
            &corrected_pass,
        ],
        false,
    );
    assert_eq!(review.summary, "test passed");
    assert_eq!(review.entries.len(), 3);
    assert_eq!(selected(&review).event_id, corrected_pass.event_id);
    assert_eq!(selected(&review).revision, 1);
}

#[test]
fn terminal_outcome_is_not_a_check_and_partial_coverage_is_visible() {
    let end = completed(2);
    let review = project(&[&end], true);
    assert_eq!(
        review.summary,
        "Turn completed · No check recorded on this page. · partial evidence"
    );
    assert_eq!(selected(&review).label, "completed");
    let review = project(&[], false);
    assert_eq!(review.summary, "No check recorded");
    assert!(review.entries.is_empty());
    assert_eq!(review.selected, None);
}

#[test]
fn an_edit_with_the_same_timestamp_does_not_prove_order() {
    let pass = check(1, "test", "passed", None);
    let edit = Observation {
        event_id: "same-time-edit".into(),
        ..event(
            1,
            ObservationKind::FileEdit(FileEdit {
                updated: 1,
                ..FileEdit::default()
            }),
        )
    };
    let review = project(&[&edit, &pass], false);
    assert_eq!(
        review.summary,
        "test passed · Check/change order unknown from recorded times."
    );
    assert_eq!(selected(&review).event_id, edit.event_id);
}

#[test]
fn any_later_check_counts_even_without_a_pass() {
    let pass = check(1, "test", "passed", None);
    let edit = event(
        2,
        ObservationKind::FileEdit(FileEdit {
            updated: 1,
            ..FileEdit::default()
        }),
    );

    for (result, summary) in [
        ("failed", "lint failed"),
        ("unknown", "lint result unknown"),
    ] {
        let later = check(3, "lint", result, None);
        let review = project(&[&pass, &edit, &later], false);
        assert_eq!(review.summary, summary);
        assert_eq!(selected(&review).event_id, later.event_id);
    }

    let review = project(&[&pass, &edit], true);
    assert!(
        review
            .summary
            .contains("No later check recorded on this page.")
    );
    assert!(review.summary.contains("partial evidence"));
    assert!(!review.summary.contains("in this scope"));
    assert!(!review.summary.contains("test passed"));
}

#[test]
fn retry_needs_strictly_ordered_recorded_times() {
    let pass = check(2, "test", "passed", Some("call"));
    for time in [0, 2] {
        let failed = Observation {
            event_id: "early-display-failure".into(),
            ..check(time, "test", "failed", Some("call"))
        };
        let review = project(&[&pass, &failed], false);
        assert_eq!(review.summary, "Check results recorded · 1 failed check");
    }
}

#[test]
fn a_dated_record_cannot_hide_undated_check_or_change_evidence() {
    let pass = check(1, "test", "passed", None);
    let edit = event(2, ObservationKind::FileEdit(FileEdit::default()));
    for undated in [
        check(0, "lint", "unknown", None),
        event(0, ObservationKind::FileEdit(FileEdit::default())),
    ] {
        let review = project(&[&pass, &edit, &undated], false);
        assert!(review.summary.contains("Check/change order unknown"));
        assert!(!review.summary.contains("No later check"));
    }
}

fn artifact_revision(
    at: u64,
    token: char,
    origin: ObservationArtifactRevisionOrigin,
    linked_event: Option<(&str, Option<&str>)>,
) -> Observation {
    event(
        at,
        ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: "workspace".into(),
            revision: ArtifactRevisionValue::Known(format!(
                "sha256:{}",
                token.to_string().repeat(64)
            )),
            origin,
            linked_fact: linked_event.map(|(event_id, operation)| ArtifactRevisionLink {
                event_id: event_id.into(),
                revision: 0,
                operation_id: operation.map(str::to_owned),
            }),
        }),
    )
}

#[test]
fn artifact_revision_verdict_is_exposed_without_changing_chronology_summary() {
    let pass = check(2, "test", "passed", Some("op"));
    let artifact = artifact_revision(
        1,
        'e',
        ObservationArtifactRevisionOrigin::ProducerDeclared,
        Some(("event-2", Some("op"))),
    );
    let end = completed(3);
    let review = project(&[&end, &artifact, &pass], false);
    let revision = review.revision.as_ref().expect("revision presentation");
    assert_eq!(revision.verdict, "passed_for_recorded_revision");
    assert_eq!(revision.scope.worker_id, None);
    assert_eq!(review.summary, "test passed · passed_for_recorded_revision");
    assert!(!review.summary.contains("Current worktree"));
    assert_eq!(
        review
            .entries
            .iter()
            .map(|entry| entry.kind)
            .collect::<Vec<_>>(),
        ["Check", "Lifecycle"]
    );

    let failed = check(2, "test", "failed", Some("op"));
    let failed_artifact = artifact_revision(
        1,
        'f',
        ObservationArtifactRevisionOrigin::ProducerDeclared,
        Some(("event-2", Some("op"))),
    );
    let review = project(&[&failed_artifact, &failed, &end], false);
    assert_eq!(
        review.revision.as_ref().unwrap().verdict,
        "failed_for_recorded_revision"
    );
    assert!(review.summary.contains("failed_for_recorded_revision"));
}

#[test]
fn chronological_or_partial_turn_evidence_never_claims_exact_revision_proof() {
    let pass = check(2, "test", "passed", None);
    let later = event(
        3,
        ObservationKind::FileEdit(FileEdit {
            updated: 1,
            ..FileEdit::default()
        }),
    );
    let review = project(&[&pass, &later], false);
    assert_eq!(
        review.summary,
        "Reported change after the test passed · No later check recorded in this scope."
    );
    let revision = review.revision.as_ref().unwrap();
    assert_eq!(revision.verdict, "passed_before_later_change");
    assert_ne!(revision.verdict, "passed_for_recorded_revision");
    assert!(!review.summary.contains("passed_for_recorded_revision"));
    assert!(revision.next_human_action.contains("later recorded change"));
    assert!(!review.summary.contains("Current worktree"));

    let unlinked = project(&[&pass], false);
    assert_eq!(
        unlinked.revision.as_ref().unwrap().verdict,
        "revision_or_coverage_unknown"
    );
    assert_eq!(unlinked.summary, "test passed");

    let end = completed(3);
    let artifact = artifact_revision(
        1,
        'e',
        ObservationArtifactRevisionOrigin::ProducerDeclared,
        Some(("event-2", Some("op"))),
    );
    let exact_pass = check(2, "test", "passed", Some("op"));
    let partial = project(&[&artifact, &exact_pass, &end], true);
    assert_eq!(
        partial.revision.as_ref().unwrap().verdict,
        "revision_or_coverage_unknown"
    );
    assert!(partial.summary.contains("partial evidence"));
    assert!(partial.summary.contains("revision_or_coverage_unknown"));
    assert!(!partial.summary.contains("passed_for_recorded_revision"));

    let completed_only = project(&[&end], false);
    assert_eq!(
        completed_only.revision.as_ref().unwrap().verdict,
        "no_applicable_check_recorded"
    );
    assert_eq!(completed_only.summary, "Turn completed · No check recorded");
}

#[test]
fn turn_verification_requires_rerun_after_fail_edit_pass_edit() {
    let scope = OutcomeScopeKey::from_observation(&event(
        1,
        ObservationKind::Check {
            category: "test".into(),
            result: "failed".into(),
        },
    ))
    .unwrap();
    let failed = check(1, "test", "failed", Some("op-1"));
    let first_edit = event(
        2,
        ObservationKind::FileEdit(FileEdit {
            updated: 1,
            ..FileEdit::default()
        }),
    );
    let passed = check(3, "test", "passed", Some("op-2"));
    let later_edit = event(
        4,
        ObservationKind::FileEdit(FileEdit {
            deleted: 1,
            ..FileEdit::default()
        }),
    );
    let review = project_with_scope(
        &[&failed, &first_edit, &passed, &later_edit],
        Some(&scope),
        Coverage::Complete,
    );
    assert_eq!(review.verification.status, VerificationStatus::Stale);
    assert_eq!(
        review.verification.status_label(),
        "Check stale · rerun required"
    );
    assert!(review.verification.requires_rerun());
    assert_eq!(review.verification.checks.len(), 1);
    let check = &review.verification.checks[0];
    assert_eq!(check.category, "test");
    assert_eq!(check.result, CheckResult::Passed);
    assert!(check.stale);
    assert!(check.requires_rerun);
    assert_eq!(check.changes_after.len(), 1);
    assert_eq!(check.state_label(), "stale · rerun required");
    assert!(
        review
            .verification
            .summary()
            .contains("test stale · rerun required")
    );
    let rows = review.verification_rows();
    assert!(rows.iter().any(|row| row.label == "Check currency" && row.value == "Check stale · rerun required"));
    assert!(
        rows.iter()
            .any(|row| row.label == "After latest check" && row.value.contains("rerun required"))
    );
}

#[test]
fn turn_verification_unknown_ordering_and_completion_without_checks_stay_unverified() {
    let pass = check(5, "test", "passed", Some("op-pass"));
    let mut same_time_edit = event(
        5,
        ObservationKind::FileEdit(FileEdit {
            updated: 1,
            ..FileEdit::default()
        }),
    );
    same_time_edit.event_id = "same-time-edit".into();
    let scope = OutcomeScopeKey::from_observation(&pass).unwrap();
    let review = project_with_scope(&[&pass, &same_time_edit], Some(&scope), Coverage::Complete);
    assert_eq!(review.verification.status, VerificationStatus::Unknown);
    assert!(review.verification.checks[0].ordering_unknown);
    assert!(review.verification.checks[0].requires_rerun);
    assert_eq!(
        review.verification.checks[0].state_label(),
        "ordering unknown · cannot verify"
    );

    let end = completed(6);
    let scope = OutcomeScopeKey::from_observation(&end).unwrap();
    let review = project_with_scope(&[&end], Some(&scope), Coverage::Complete);
    assert_eq!(review.verification.status, VerificationStatus::Unknown);
    assert!(review.verification.checks.is_empty());
    assert_eq!(
        review.verification.summary(),
        "Unverified · no check recorded for this turn"
    );
    assert_eq!(review.reported_state.as_deref(), Some("completed"));
    assert!(!review.verification.requires_rerun());
}

#[test]
fn sibling_worker_or_turn_pass_never_verifies_selected_turn_review() {
    let failed = check(10, "test", "failed", Some("op-failed"));
    let mut sibling_worker = check(20, "test", "passed", Some("op-worker-b"));
    sibling_worker.identity.worker_id = Some("worker-b".into());
    let mut sibling_turn = check(30, "test", "passed", Some("op-turn-b"));
    sibling_turn.identity.turn_id = Some("turn-b".into());
    let scope = OutcomeScopeKey::from_observation(&failed).unwrap();
    let review = project_with_scope(
        &[&failed, &sibling_worker, &sibling_turn],
        Some(&scope),
        Coverage::Complete,
    );
    assert_eq!(review.entries.len(), 1);
    assert_eq!(review.entries[0].event_id, failed.event_id);
    assert_eq!(review.verification.status, VerificationStatus::Failed);
    assert_eq!(review.verification.checks.len(), 1);
    assert_eq!(review.verification.checks[0].result, CheckResult::Failed);
    assert!(!review.verification.requires_rerun());
    assert!(!review.summary.contains("passed"));
}

#[test]
fn turn_review_binds_action_sequence_result_and_verification_to_exact_worker() {
    let scope =
        OutcomeScopeKey::from_observation(&check(3, "test", "failed", Some("op-check"))).unwrap();
    let mut tool = event(
        1,
        ObservationKind::Tool {
            category: "shell".into(),
            result: "succeeded".into(),
            operation: None,
        },
    );
    tool.identity.operation_id = Some("op-shell".into());
    let edit = event(
        2,
        ObservationKind::FileEdit(FileEdit {
            updated: 2,
            ..FileEdit::default()
        }),
    );
    let failed = check(3, "test", "failed", Some("op-check"));
    let end = completed(4);
    let mut sibling_pass = check(5, "test", "passed", Some("op-sib"));
    sibling_pass.identity.worker_id = Some("worker-b".into());
    let review = project_with_scope(
        &[&tool, &edit, &failed, &end, &sibling_pass],
        Some(&scope),
        Coverage::Complete,
    );
    assert_eq!(review.entries.len(), 4);
    assert_eq!(
        review
            .entries
            .iter()
            .map(|entry| entry.kind)
            .collect::<Vec<_>>(),
        ["Tool", "Reported edit", "Check", "Lifecycle"]
    );
    assert!(review.entries[0].label.contains("shell"));
    assert!(review.entries[0].label.contains("succeeded"));
    assert!(review.entries[2].label.contains("failed"));
    assert_eq!(review.reported_state.as_deref(), Some("completed"));
    assert_eq!(review.verification.status, VerificationStatus::Failed);
    assert_eq!(review.verification.checks.len(), 1);
    assert_eq!(review.verification.checks[0].category, "test");
    assert_eq!(review.verification.checks[0].result, CheckResult::Failed);
    assert!(!review.verification.status_label().contains("Verified"));
}
