use crate::session_evidence::summary::project_session_summary;
use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use agenturm_kernel::permission::{
    PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
};
use agenturm_kernel::work_summary::{
    CheckResult, CoverageReason, CoverageState, FactRef, OutcomeState, PendingRequestReason,
    SummaryValue, VerificationStatus,
};
use agenturm_kernel::{
    ExtensionId, FileChange, FileEdit, Observation, ObservationIdentity, ObservationKind,
    ReadSnapshot,
};
use agenturm_ui::{
    HomeEvidence, RecordedSession, RequestEntry, RequestProof, ReviewVersion, WorkAnchor,
};

const SOURCE: &str = "harness.synthetic-e04";
const OTHER_SOURCE: &str = "harness.synthetic-e04-other";
const SESSION: &str = "same-session";
const OTHER_SESSION: &str = "other-session";
const TURN: &str = "same-turn";
const WORKER: &str = "same-worker";

fn session_record() -> RecordedSession {
    RecordedSession {
        harness_id: SOURCE.into(),
        provider_display_name: None,
        session_id: SESSION.into(),
        worker_id: Some(WORKER.into()),
        task_title: None,
        native_context: None,
        project_path: None,
        project_origin: None,
        updated_at_unix_ns: 10,
        snapshot_id: ReadSnapshot::from(1),
        state: None,
        reason: None,
        turn_id: Some(TURN.into()),
        worker_failures: Vec::new(),
        worker_failures_truncated: false,
        parent_session_id: None,
        relationship_kind: None,
        review_version: ReviewVersion {
            receipt_sequence: 7,
            retained_observations: 3,
        },
        reviewed: false,
        review_status_known: false,
        pending_status_known: true,
        history_identity: None,
        pending_requests: Vec::new(),
        home_evidence: HomeEvidence::default(),
    }
}

fn observation(event_id: &str, revision: u32, at: u64, kind: ObservationKind) -> Observation {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = Some(TURN.into());
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: event_id.into(),
        revision,
        identity,
        observed_at_unix_ns: at,
        kind,
    }
}

fn with_source(mut row: Observation, source: &str) -> Observation {
    row.harness_id = ExtensionId::parse(source).unwrap();
    row
}

fn with_session(mut row: Observation, session: &str) -> Observation {
    row.identity.session_id = Some(session.into());
    row
}

fn with_worker(mut row: Observation, worker: &str) -> Observation {
    row.identity.worker_id = Some(worker.into());
    row
}

fn with_turn(mut row: Observation, turn: &str) -> Observation {
    row.identity.turn_id = Some(turn.into());
    row
}

fn with_scope(
    row: Observation,
    source: &str,
    session: &str,
    worker: &str,
    turn: &str,
) -> Observation {
    with_turn(
        with_worker(with_session(with_source(row, source), session), worker),
        turn,
    )
}

fn check(event_id: &str, at: u64, category: &str, result: &str) -> Observation {
    observation(
        event_id,
        0,
        at,
        ObservationKind::Check {
            category: category.into(),
            result: result.into(),
        },
    )
}

fn lifecycle(event_id: &str, at: u64, state: &str) -> Observation {
    observation(
        event_id,
        0,
        at,
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: None,
        },
    )
}

fn edit(event_id: &str, at: u64, added: u16) -> Observation {
    let mut row = observation(
        event_id,
        0,
        at,
        ObservationKind::FileEdit(FileEdit {
            added,
            ..FileEdit::default()
        }),
    );
    row.identity.operation_id = Some("edit-op".into());
    row
}

fn change(event_id: &str, at: u64, files: u16) -> Observation {
    let mut row = observation(
        event_id,
        0,
        at,
        ObservationKind::FileChange(FileChange {
            files,
            digest: "a".repeat(64),
        }),
    );
    row.identity.operation_id = Some("patch-op".into());
    row
}

fn request(
    event_id: &str,
    at: u64,
    request_id: &str,
    kind: NativeRequestKind,
    state: NativeRequestState,
) -> Observation {
    observation(
        event_id,
        0,
        at,
        ObservationKind::NativeRequest(NativeRequest {
            request_id: request_id.into(),
            request_kind: kind,
            state,
        }),
    )
}

fn decision(event_id: &str, at: u64, request_id: Option<&str>) -> Observation {
    observation(
        event_id,
        0,
        at,
        ObservationKind::PermissionDecision(PermissionDecision {
            request_id: request_id.map(str::to_owned),
            decision: PermissionDecisionKind::Allowed,
            capability: "shell".into(),
            target: "synthetic command".into(),
            scope: PermissionScope::Session,
            origin: PermissionOrigin::User,
        }),
    )
}

fn tool_success(event_id: &str, at: u64, category: &str) -> Observation {
    observation(
        event_id,
        0,
        at,
        ObservationKind::Tool {
            category: category.into(),
            result: "succeeded".into(),
            operation: None,
        },
    )
}

fn assistant_claim(event_id: &str, at: u64) -> Observation {
    observation(
        event_id,
        0,
        at,
        ObservationKind::Message {
            role: "assistant".into(),
        },
    )
}

fn request_entry(event_id: &str, timestamp: u64, kind: Option<NativeRequestKind>) -> RequestEntry {
    RequestEntry {
        owner: WorkAnchor {
            source: SOURCE.into(),
            session: SESSION.into(),
            worker: Some(WORKER.into()),
            turn: Some(TURN.into()),
        },
        event_id: event_id.into(),
        revision: 0,
        timestamp,
        reason: "approval".into(),
        kind,
        command: None,
        seen: true,
        proof: RequestProof {
            snapshot_id: ReadSnapshot::from(1),
            history_identity: None,
        },
    }
}

fn refs(rows: &[Observation]) -> Vec<&Observation> {
    rows.iter().collect()
}

fn assert_scope_fact(fact: &FactRef, event_id: &str, at: u64) {
    assert_eq!(fact.source_id.as_str(), SOURCE);
    assert_eq!(fact.session_id.as_deref(), Some(SESSION));
    assert_eq!(fact.worker_id.as_deref(), Some(WORKER));
    assert_eq!(fact.turn_id.as_deref(), Some(TURN));
    assert_eq!(fact.event_id, event_id);
    assert_eq!(fact.revision, 0);
    assert_eq!(fact.observed_at_unix_ns, Some(at));
    assert_eq!(fact.snapshot_id, Some(ReadSnapshot::from(1)));
}

#[test]
fn v2_e04_complete_only() {
    let rows = vec![
        lifecycle("turn-start", 10, "running"),
        tool_success("unrelated-command", 12, "shell"),
        assistant_claim("assistant-claim", 13),
        lifecycle("turn-end", 20, "completed"),
    ];
    let session = session_record();
    let summary = project_session_summary(&session, &refs(&rows), None, false);

    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("recorded completed turn has a separate known outcome");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
    assert_scope_fact(&outcome.fact, "turn-end", 20);
    // Agent completion without any admitted check never implies verification.
    assert_eq!(summary.verification, SummaryValue::Unknown);
    assert!(
        summary
            .evidence_refs
            .iter()
            .all(|fact| fact.event_id != "turn-end" || fact.observed_at_unix_ns == Some(20))
    );

    // Positive control: an explicit passing check is required for Passed.
    let mut with_check = rows;
    with_check.push(check("explicit-check", 19, "test", "passed"));
    let checked = project_session_summary(&session, &refs(&with_check), None, false);
    let SummaryValue::Known(verification) = &checked.verification else {
        panic!("explicit check is summarized");
    };
    assert_eq!(verification.status, VerificationStatus::Passed);
    assert_eq!(verification.checks_total, SummaryValue::Known(1));
}

#[test]
fn v2_e04_passed() {
    let rows = vec![
        edit("change-before-check", 10, 2),
        check("test-pass", 20, "test", "passed"),
        lifecycle("turn-end", 30, "completed"),
    ];
    let summary = project_session_summary(&session_record(), &refs(&rows), None, false);

    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("completed outcome remains separate");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
    assert_scope_fact(&outcome.fact, "turn-end", 30);
    let SummaryValue::Known(verification) = &summary.verification else {
        panic!("passing check after the change is visible");
    };
    assert_eq!(verification.status, VerificationStatus::Passed);
    assert_eq!(verification.checks_total, SummaryValue::Known(1));
    assert_eq!(verification.failed_checks, SummaryValue::Known(0));
    assert_eq!(verification.checks.len(), 1);
    assert_eq!(verification.checks[0].category, "test");
    assert_eq!(verification.checks[0].result, CheckResult::Passed);
    assert_scope_fact(&verification.checks[0].fact, "test-pass", 20);
    for event_id in ["change-before-check", "test-pass", "turn-end"] {
        assert!(
            summary
                .evidence_refs
                .iter()
                .any(|fact| fact.event_id == event_id),
            "missing supporting evidence {event_id}"
        );
    }

    // Negative control: a later edit in another worker/turn/source does not
    // stale or leak into the selected scope.
    let mut other = edit("other-scope-edit", 25, 9);
    other = with_scope(other, OTHER_SOURCE, OTHER_SESSION, "worker-b", "turn-b");
    let mut rows_with_other = rows;
    rows_with_other.push(other);
    let isolated = project_session_summary(&session_record(), &refs(&rows_with_other), None, false);
    let SummaryValue::Known(verification) = &isolated.verification else {
        panic!("selected scope remains verified");
    };
    assert_eq!(verification.status, VerificationStatus::Passed);
    assert!(
        isolated
            .evidence_refs
            .iter()
            .all(|fact| fact.event_id != "other-scope-edit")
    );
    for fact in &isolated.evidence_refs {
        assert_eq!(fact.source_id.as_str(), SOURCE);
        assert_eq!(fact.session_id.as_deref(), Some(SESSION));
        assert_eq!(fact.worker_id.as_deref(), Some(WORKER));
        assert_eq!(fact.turn_id.as_deref(), Some(TURN));
    }
}

#[test]
fn v2_e04_failed() {
    let rows = vec![
        check("test-fail", 10, "test", "failed"),
        lifecycle("turn-end", 20, "completed"),
    ];
    let summary = project_session_summary(&session_record(), &refs(&rows), None, false);

    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("completed outcome is separate from failed verification");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
    assert_eq!(outcome.state, OutcomeState::Completed);
    assert!(!outcome.state.is_failure());
    let SummaryValue::Known(verification) = &summary.verification else {
        panic!("failed check remains visible on a completed turn");
    };
    assert_eq!(verification.status, VerificationStatus::Failed);
    assert_eq!(verification.checks_total, SummaryValue::Known(1));
    assert_eq!(verification.failed_checks, SummaryValue::Known(1));
    assert_eq!(verification.checks.len(), 1);
    assert_eq!(verification.checks[0].result, CheckResult::Failed);
    assert_scope_fact(&verification.checks[0].fact, "test-fail", 10);
    assert!(
        summary
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "test-fail")
    );

    // Positive control: a later pass for the same check retry changes the
    // current status while the historical failed fact stays visible.
    let retried = vec![
        check("test-fail", 10, "test", "failed"),
        check("test-retry-pass", 15, "test", "passed"),
        lifecycle("turn-end", 20, "completed"),
    ];
    let retried = project_session_summary(&session_record(), &refs(&retried), None, false);
    let SummaryValue::Known(verification) = &retried.verification else {
        panic!("retried check summarized");
    };
    assert_eq!(verification.status, VerificationStatus::Passed);
    assert_eq!(verification.checks_total, SummaryValue::Known(2));
    assert_eq!(verification.failed_checks, SummaryValue::Known(1));
    assert!(
        verification
            .checks
            .iter()
            .any(|check| check.fact.event_id == "test-fail" && check.result == CheckResult::Failed)
    );

    // Negative control: a failure in a different check category is not hidden
    // by a later passing category.
    let separate = vec![
        check("lint-fail", 10, "lint", "failed"),
        check("test-pass", 15, "test", "passed"),
        lifecycle("turn-end", 20, "completed"),
    ];
    let separate = project_session_summary(&session_record(), &refs(&separate), None, false);
    let SummaryValue::Known(verification) = &separate.verification else {
        panic!("separate categories summarized");
    };
    assert_eq!(verification.status, VerificationStatus::Failed);
    assert_eq!(verification.failed_checks, SummaryValue::Known(1));
}

#[test]
fn v2_e04_stale() {
    let rows = vec![
        check("test-pass", 10, "test", "passed"),
        edit("edit-after-pass", 20, 1),
        lifecycle("turn-end", 30, "completed"),
    ];
    let summary = project_session_summary(&session_record(), &refs(&rows), None, false);

    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("completed outcome remains separate");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
    let SummaryValue::Known(verification) = &summary.verification else {
        panic!("stale verification is reported with exact evidence");
    };
    assert_eq!(verification.status, VerificationStatus::Stale);
    assert_eq!(verification.checks_total, SummaryValue::Known(1));
    assert_eq!(verification.failed_checks, SummaryValue::Known(0));
    assert_eq!(verification.checks.len(), 1);
    assert_scope_fact(&verification.checks[0].fact, "test-pass", 10);
    for event_id in ["test-pass", "edit-after-pass", "turn-end"] {
        assert!(
            summary
                .evidence_refs
                .iter()
                .any(|fact| fact.event_id == event_id),
            "missing supporting stale evidence {event_id}"
        );
    }

    // Positive control: a later pass after the edit makes verification current.
    let freshly_checked = vec![
        check("test-pass", 10, "test", "passed"),
        edit("edit-after-pass", 20, 1),
        check("test-fresh-pass", 25, "test", "passed"),
        lifecycle("turn-end", 30, "completed"),
    ];
    let fresh = project_session_summary(&session_record(), &refs(&freshly_checked), None, false);
    let SummaryValue::Known(verification) = &fresh.verification else {
        panic!("fresh check summarized");
    };
    assert_eq!(verification.status, VerificationStatus::Passed);
    assert_eq!(verification.checks_total, SummaryValue::Known(2));
    assert!(
        verification
            .checks
            .iter()
            .any(|check| check.fact.event_id == "test-fresh-pass")
    );

    // Failed checks stay Failed even when a later edit arrives; they are not
    // silently converted into a clean stale pass.
    let failed_then_edit = vec![
        check("test-fail", 10, "test", "failed"),
        change("patch-after-fail", 20, 2),
        lifecycle("turn-end", 30, "completed"),
    ];
    let failed = project_session_summary(&session_record(), &refs(&failed_then_edit), None, false);
    let SummaryValue::Known(verification) = &failed.verification else {
        panic!("failed stale check summarized");
    };
    assert_eq!(verification.status, VerificationStatus::Failed);
    assert!(
        summary
            .evidence_refs
            .iter()
            .all(|fact| fact.worker_id.as_deref() == Some(WORKER))
    );
}

#[test]
fn v2_e04_request() {
    let request_id = "a".repeat(64);
    let unrelated_id = "b".repeat(64);
    let rows = vec![
        request(
            "approval-request",
            10,
            &request_id,
            NativeRequestKind::Approval,
            NativeRequestState::Requested,
        ),
        tool_success("unrelated-tool-success", 15, "shell"),
        assistant_claim("assistant-wait-note", 16),
        lifecycle("turn-running", 17, "running"),
    ];
    let session = session_record();
    let summary = project_session_summary(&session, &refs(&rows), None, false);
    let SummaryValue::Known(pending) = &summary.pending_request else {
        panic!("unrelated tool success cannot clear a pending approval");
    };
    assert_eq!(pending.kind, Some(NativeRequestKind::Approval));
    assert_eq!(pending.reason, PendingRequestReason::Approval);
    assert_scope_fact(&pending.fact, "approval-request", 10);
    assert!(
        summary
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "approval-request")
    );

    // Adversarial: an unrelated decision, a differently scoped decision and a
    // terminal end for another scope never resolve this wait.
    let mut other_worker_decision = with_worker(
        decision("other-worker-decision", 20, Some(&request_id)),
        "worker-b",
    );
    other_worker_decision.identity.turn_id = Some(TURN.into());
    let mut other_turn_end = with_turn(lifecycle("other-turn-end", 21, "completed"), "turn-b");
    other_turn_end.identity.worker_id = Some(WORKER.into());
    let unrelated_decision = decision("unrelated-decision", 22, Some(&unrelated_id));
    let closed_as_other_kind = request(
        "closed-as-user-input",
        23,
        &request_id,
        NativeRequestKind::UserInput,
        NativeRequestState::Closed,
    );
    let mut adversarial = rows.clone();
    adversarial.extend([
        other_worker_decision,
        other_turn_end,
        unrelated_decision,
        closed_as_other_kind,
    ]);
    let still_pending = project_session_summary(&session, &refs(&adversarial), None, false);
    let SummaryValue::Known(pending) = &still_pending.pending_request else {
        panic!("unrelated events cannot clear pending approval");
    };
    assert_scope_fact(&pending.fact, "approval-request", 10);

    // Positive control 1: explicit permission resolution for the exact request
    // and scope clears only the wait.
    let mut resolved = rows.clone();
    resolved.push(decision("approval-allowed", 25, Some(&request_id)));
    let resolved = project_session_summary(&session, &refs(&resolved), None, false);
    assert_eq!(resolved.pending_request, SummaryValue::Absent);

    // Positive control 2: authoritative end of the exact turn clears the wait.
    let mut ended = rows;
    ended.push(lifecycle("turn-ended", 25, "completed"));
    let ended = project_session_summary(&session, &refs(&ended), None, false);
    assert_eq!(ended.pending_request, SummaryValue::Absent);
    let SummaryValue::Known(outcome) = &ended.outcome else {
        panic!("authoritative end is also a recorded outcome");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
}

#[test]
fn v2_e04_request_entry_resolution() {
    let request_id = "c".repeat(64);
    let mut session = session_record();
    session.pending_requests.push(request_entry(
        "stored-wait",
        10,
        Some(NativeRequestKind::Approval),
    ));
    let rows = vec![
        request(
            "stored-wait",
            10,
            &request_id,
            NativeRequestKind::Approval,
            NativeRequestState::Requested,
        ),
        tool_success("unrelated-shell", 15, "shell"),
    ];
    let summary = project_session_summary(&session, &refs(&rows), None, false);
    let SummaryValue::Known(pending) = &summary.pending_request else {
        panic!("stored wait survives unrelated tool success");
    };
    assert_eq!(pending.kind, Some(NativeRequestKind::Approval));
    assert_eq!(pending.seen, Some(true));
    assert_scope_fact(&pending.fact, "stored-wait", 10);

    // Explicit matching request closure resolves the stored wait.
    let mut closed = rows.clone();
    closed.push(request(
        "stored-wait-close",
        20,
        &request_id,
        NativeRequestKind::Approval,
        NativeRequestState::Closed,
    ));
    let closed = project_session_summary(&session, &refs(&closed), None, false);
    assert_eq!(closed.pending_request, SummaryValue::Absent);

    // A decision for a different request ID does not clear the stored wait.
    let unrelated = decision("different-answer", 20, Some(&"d".repeat(64)));
    let mut unrelated_rows = rows.clone();
    unrelated_rows.push(unrelated);
    let unresolved = project_session_summary(&session, &refs(&unrelated_rows), None, false);
    assert!(matches!(unresolved.pending_request, SummaryValue::Known(_)));

    // Same-scope authoritative turn end resolves the stored wait.
    let mut ended = rows;
    ended.push(lifecycle("stored-wait-end", 20, "failed"));
    let ended = project_session_summary(&session, &refs(&ended), None, false);
    assert_eq!(ended.pending_request, SummaryValue::Absent);
}

#[test]
fn v2_e04_unknown_and_ordering() {
    // Unavailable/unknown check results and successful unrelated commands
    // never become an inferred test pass.
    let unknown_rows = vec![
        edit("edit-before-unknown", 10, 1),
        check("check-unknown", 20, "test", "unknown"),
        tool_success("unrelated-shell", 25, "shell"),
        lifecycle("turn-end", 30, "completed"),
    ];
    let summary = project_session_summary(&session_record(), &refs(&unknown_rows), None, false);
    let SummaryValue::Known(verification) = &summary.verification else {
        panic!("unknown check is still reported as a check fact");
    };
    assert_eq!(verification.status, VerificationStatus::Unknown);
    assert_eq!(verification.checks_total, SummaryValue::Known(1));
    assert_eq!(verification.failed_checks, SummaryValue::Known(0));
    assert_eq!(verification.checks[0].result, CheckResult::Unknown);
    assert_ne!(verification.status, VerificationStatus::Passed);

    // A passing check with no recorded time cannot prove ordering against a
    // later visible edit; missing time stays unknown rather than guessed.
    let missing_time = vec![
        check("timeless-pass", 0, "test", "passed"),
        edit("later-visible-edit", 20, 1),
        lifecycle("turn-end", 30, "completed"),
    ];
    let summary = project_session_summary(&session_record(), &refs(&missing_time), None, false);
    let SummaryValue::Known(verification) = &summary.verification else {
        panic!("timeless pass reported");
    };
    assert_eq!(verification.status, VerificationStatus::Unknown);
    assert_eq!(verification.checks[0].fact.observed_at_unix_ns, None);

    // Same recorded timestamp does not prove a later edit either: a tie
    // cannot establish that the pass followed the edit, so it stays unknown.
    let same_time = vec![
        check("same-time-pass", 10, "test", "passed"),
        edit("same-time-edit", 10, 1),
        lifecycle("turn-end", 20, "completed"),
    ];
    let same = project_session_summary(&session_record(), &refs(&same_time), None, false);
    let SummaryValue::Known(verification) = &same.verification else {
        panic!("same-time pass reported");
    };
    assert_eq!(verification.status, VerificationStatus::Unknown);
}

#[test]
fn v2_e04_coverage_flags() {
    let mut rows = Vec::new();
    for index in 0..40_u64 {
        let result = if index == 0 { "failed" } else { "passed" };
        rows.push(check(
            &format!("check-{index:02}"),
            index + 1,
            "test",
            result,
        ));
    }
    rows.push(edit("late-edit", 100, 1));
    let session = session_record();
    let summary = project_session_summary(&session, &refs(&rows), None, false);
    assert_eq!(summary.evidence_coverage.state, CoverageState::Partial);
    assert!(summary.evidence_coverage.collection_truncated);
    assert!(!summary.evidence_coverage.page_truncated);
    assert!(
        summary
            .evidence_coverage
            .has_reason(CoverageReason::CollectionLimitReached)
    );
    let SummaryValue::Known(verification) = &summary.verification else {
        panic!("bounded checks summarized");
    };
    assert_eq!(verification.status, VerificationStatus::Stale);
    assert_eq!(verification.checks_total, SummaryValue::Known(40));
    assert_eq!(verification.failed_checks, SummaryValue::Known(1));
    assert_eq!(verification.checks.len(), 32);
    assert!(verification.checks_truncated);
    assert_eq!(verification.checks[0].fact.event_id, "check-08");
    assert!(
        summary
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "late-edit")
    );
    assert!(
        summary
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "check-39")
    );

    let partial = project_session_summary(&session, &refs(&rows), None, true);
    assert_eq!(partial.evidence_coverage.state, CoverageState::Partial);
    assert!(partial.evidence_coverage.page_truncated);
    assert!(partial.evidence_coverage.collection_truncated);
    assert!(
        partial
            .evidence_coverage
            .has_reason(CoverageReason::EarlierObservationsOmitted)
    );
    assert!(
        partial
            .evidence_coverage
            .has_reason(CoverageReason::CollectionLimitReached)
    );
    let SummaryValue::Partial(verification) = &partial.verification else {
        panic!("partial verification keeps partial label");
    };
    assert_eq!(verification.status, VerificationStatus::Stale);
    assert_eq!(verification.checks_total, SummaryValue::Unknown);
    assert_eq!(verification.failed_checks, SummaryValue::Unknown);
    assert_eq!(verification.checks.len(), 32);
    assert!(verification.checks_truncated);
}

#[test]
fn v2_e04_scope_isolation() {
    let mut pinned = session_record();
    pinned.worker_id = Some("worker-a".into());
    pinned.turn_id = Some("turn-1".into());
    let request_a = "e".repeat(64);
    let request_b = "f".repeat(64);
    let rows = vec![
        with_scope(edit("a-edit", 8, 1), SOURCE, SESSION, "worker-a", "turn-1"),
        with_scope(
            request(
                "a-request",
                9,
                &request_a,
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
            SOURCE,
            SESSION,
            "worker-a",
            "turn-1",
        ),
        with_scope(
            check("a-pass", 10, "test", "passed"),
            SOURCE,
            SESSION,
            "worker-a",
            "turn-1",
        ),
        with_scope(
            lifecycle("a-running", 12, "running"),
            SOURCE,
            SESSION,
            "worker-a",
            "turn-1",
        ),
        with_scope(
            check("b-fail", 30, "test", "failed"),
            SOURCE,
            SESSION,
            "worker-b",
            "turn-1",
        ),
        with_scope(
            lifecycle("b-end", 31, "failed"),
            SOURCE,
            SESSION,
            "worker-b",
            "turn-1",
        ),
        with_scope(
            request(
                "b-request",
                32,
                &request_b,
                NativeRequestKind::UserInput,
                NativeRequestState::Requested,
            ),
            SOURCE,
            SESSION,
            "worker-b",
            "turn-1",
        ),
        with_scope(
            check("turn2-fail", 40, "lint", "failed"),
            SOURCE,
            SESSION,
            "worker-a",
            "turn-2",
        ),
        with_scope(
            lifecycle("turn2-end", 41, "interrupted"),
            SOURCE,
            SESSION,
            "worker-a",
            "turn-2",
        ),
    ];
    let summary = project_session_summary(&pinned, &refs(&rows), None, false);
    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("pinned recorded outcome");
    };
    assert_eq!(outcome.state, OutcomeState::Running);
    assert_eq!(outcome.fact.event_id, "a-running");
    let SummaryValue::Known(verification) = &summary.verification else {
        panic!("pinned passed verification");
    };
    assert_eq!(verification.status, VerificationStatus::Passed);
    assert_eq!(verification.checks.len(), 1);
    assert_eq!(verification.checks[0].fact.event_id, "a-pass");
    let SummaryValue::Known(pending) = &summary.pending_request else {
        panic!("pinned pending request");
    };
    assert_eq!(pending.fact.event_id, "a-request");
    let allowed = ["a-edit", "a-request", "a-pass", "a-running"];
    for fact in &summary.evidence_refs {
        assert!(
            allowed.contains(&fact.event_id.as_str()),
            "out-of-scope fact leaked: {}",
            fact.event_id
        );
        assert_eq!(fact.worker_id.as_deref(), Some("worker-a"));
        assert_eq!(fact.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(fact.source_id.as_str(), SOURCE);
        assert_eq!(fact.session_id.as_deref(), Some(SESSION));
    }

    // Positive control: pinning worker-b selects its failed verification,
    // failed outcome and user-input wait without borrowing worker-a or turn-2.
    let mut pinned_b = pinned.clone();
    pinned_b.worker_id = Some("worker-b".into());
    let other = project_session_summary(&pinned_b, &refs(&rows), None, false);
    let SummaryValue::Known(outcome) = &other.outcome else {
        panic!("worker-b outcome");
    };
    assert_eq!(outcome.state, OutcomeState::Failed);
    assert_eq!(outcome.fact.event_id, "b-end");
    let SummaryValue::Known(verification) = &other.verification else {
        panic!("worker-b verification");
    };
    assert_eq!(verification.status, VerificationStatus::Failed);
    assert_eq!(verification.checks[0].fact.event_id, "b-fail");
    let SummaryValue::Known(pending) = &other.pending_request else {
        panic!("worker-b pending request");
    };
    assert_eq!(pending.fact.event_id, "b-request");
    assert_eq!(pending.kind, Some(NativeRequestKind::UserInput));
    let allowed_b = ["b-fail", "b-end", "b-request"];
    for fact in &other.evidence_refs {
        assert!(
            allowed_b.contains(&fact.event_id.as_str()),
            "out-of-scope fact leaked: {}",
            fact.event_id
        );
        assert_eq!(fact.worker_id.as_deref(), Some("worker-b"));
        assert_eq!(fact.turn_id.as_deref(), Some("turn-1"));
    }
}
