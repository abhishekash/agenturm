use crate::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use crate::permission::{
    PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
};
use crate::verification_outcome::{
    ChangeKind, FailureKind, OutcomeScopeKey, WaitResolutionKind, reduce_verification_outcomes,
};
use crate::work_summary::{
    CheckResult, PendingRequestReason, SummaryValue, VerificationStatus, recorded_time,
};
use crate::{
    ExtensionId, FileChange, FileEdit, Observation, ObservationIdentity, ObservationKind,
    ReadSnapshot,
};

const SOURCE: &str = "harness.synthetic-kernel-e04";
const OTHER_SOURCE: &str = "harness.synthetic-kernel-e04-other";
const SESSION: &str = "kernel-session";
const OTHER_SESSION: &str = "kernel-other-session";
const TURN: &str = "kernel-turn";
const OTHER_TURN: &str = "kernel-other-turn";
const WORKER: &str = "kernel-worker";
const OTHER_WORKER: &str = "kernel-other-worker";
const SNAPSHOT: u64 = 1;

fn base(event_id: &str, revision: u32, at: u64, kind: ObservationKind) -> Observation {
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

fn with_session(mut row: Observation, session: Option<&str>) -> Observation {
    row.identity.session_id = session.map(str::to_owned);
    row
}

fn with_worker(mut row: Observation, worker: Option<&str>) -> Observation {
    row.identity.worker_id = worker.map(str::to_owned);
    row
}

fn with_turn(mut row: Observation, turn: Option<&str>) -> Observation {
    row.identity.turn_id = turn.map(str::to_owned);
    row
}

fn check(event_id: &str, at: u64, category: &str, result: &str) -> Observation {
    base(
        event_id,
        0,
        at,
        ObservationKind::Check {
            category: category.into(),
            result: result.into(),
        },
    )
}

fn check_rev(event_id: &str, revision: u32, at: u64, category: &str, result: &str) -> Observation {
    base(
        event_id,
        revision,
        at,
        ObservationKind::Check {
            category: category.into(),
            result: result.into(),
        },
    )
}

fn lifecycle(event_id: &str, at: u64, state: &str) -> Observation {
    base(
        event_id,
        0,
        at,
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: None,
        },
    )
}

fn lifecycle_reason(event_id: &str, at: u64, state: &str, reason: &str) -> Observation {
    base(
        event_id,
        0,
        at,
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: Some(reason.into()),
        },
    )
}

fn edit(event_id: &str, at: u64) -> Observation {
    let mut row = base(
        event_id,
        0,
        at,
        ObservationKind::FileEdit(FileEdit {
            added: 1,
            ..FileEdit::default()
        }),
    );
    row.identity.operation_id = Some("edit-op".into());
    row
}

fn change(event_id: &str, at: u64) -> Observation {
    let mut row = base(
        event_id,
        0,
        at,
        ObservationKind::FileChange(FileChange {
            files: 1,
            digest: "a".repeat(64),
        }),
    );
    row.identity.operation_id = Some("change-op".into());
    row
}

fn request(
    event_id: &str,
    at: u64,
    request_id: &str,
    kind: NativeRequestKind,
    state: NativeRequestState,
) -> Observation {
    base(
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
    base(
        event_id,
        0,
        at,
        ObservationKind::PermissionDecision(PermissionDecision {
            request_id: request_id.map(str::to_owned),
            decision: PermissionDecisionKind::Allowed,
            capability: "shell".into(),
            target: "synthetic".into(),
            scope: PermissionScope::Session,
            origin: PermissionOrigin::User,
        }),
    )
}

fn tool_success(event_id: &str, at: u64, category: &str) -> Observation {
    base(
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

fn assistant(event_id: &str, at: u64) -> Observation {
    base(
        event_id,
        0,
        at,
        ObservationKind::Message {
            role: "assistant".into(),
        },
    )
}

fn scope(source: &str, session: &str, worker: Option<&str>, turn: Option<&str>) -> OutcomeScopeKey {
    OutcomeScopeKey {
        source_id: ExtensionId::parse(source).unwrap(),
        session_id: session.into(),
        worker_id: worker.map(str::to_owned),
        turn_id: turn.map(str::to_owned),
    }
}

fn refs(rows: &[Observation]) -> Vec<&Observation> {
    rows.iter().collect()
}

fn reduce(rows: &[Observation]) -> crate::verification_outcome::VerificationOutcomeReduction {
    reduce_verification_outcomes(&refs(rows), Some(ReadSnapshot::from(SNAPSHOT)), false)
}

fn assert_fact(fact: &crate::work_summary::FactRef, event_id: &str, at: u64) {
    assert_eq!(fact.source_id.as_str(), SOURCE);
    assert_eq!(fact.session_id.as_deref(), Some(SESSION));
    assert_eq!(fact.worker_id.as_deref(), Some(WORKER));
    assert_eq!(fact.turn_id.as_deref(), Some(TURN));
    assert_eq!(fact.event_id, event_id);
    assert_eq!(fact.revision, 0);
    assert_eq!(fact.observed_at_unix_ns, recorded_time(at));
    assert_eq!(fact.snapshot_id, Some(ReadSnapshot::from(SNAPSHOT)));
}

#[test]
fn v2_e04_kernel_complete_only_never_infers_verification() {
    let rows = vec![
        lifecycle("start", 10, "running"),
        tool_success("shell-success", 12, "shell"),
        assistant("assistant-claim", 13),
        lifecycle("end", 20, "completed"),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("confirmed scope");
    let outcome = scoped.outcome.as_ref().expect("turn outcome");
    assert_eq!(outcome.state, crate::work_summary::OutcomeState::Completed);
    assert_fact(&outcome.fact, "end", 20);
    assert_eq!(scoped.verification_status, VerificationStatus::Unknown);
    assert!(scoped.latest_checks.is_empty());
    assert!(scoped.checks.is_empty());
    assert_eq!(scoped.checks_total, SummaryValue::Unknown);
    assert_eq!(scoped.failed_checks, SummaryValue::Unknown);
    assert!(scoped.failures.is_empty());
    assert!(scoped.changes_after_checks.is_empty());
    assert_eq!(
        scoped.coverage.state,
        crate::work_summary::CoverageState::Complete
    );

    // Positive control: only an explicit passing check makes verification pass.
    let mut checked = rows;
    checked.push(check("explicit-pass", 19, "test", "passed"));
    let reduction = reduce(&checked);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("checked scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.checks_total, SummaryValue::Known(1));
    assert_eq!(scoped.failed_checks, SummaryValue::Known(0));
    assert_eq!(scoped.latest_checks.len(), 1);
    assert_eq!(scoped.latest_checks[0].result, CheckResult::Passed);
    assert_fact(&scoped.latest_checks[0].fact, "explicit-pass", 19);
}

#[test]
fn v2_e04_kernel_passed_stale_and_fresh() {
    // Passing check after the change is current.
    let rows = vec![
        edit("edit-before", 10),
        check("pass-after", 20, "test", "passed"),
        lifecycle("end", 30, "completed"),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.latest_checks.len(), 1);
    assert!(!scoped.latest_checks[0].stale);
    assert!(scoped.latest_checks[0].changes_after.is_empty());
    assert!(scoped.changes_after_checks.is_empty());
    assert!(
        scoped
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "edit-before")
    );
    assert!(
        scoped
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "pass-after")
    );

    // Passing check before a later edit is stale for that edit.
    let stale_rows = vec![
        check("pass-before", 10, "test", "passed"),
        edit("edit-after", 20),
        lifecycle("end", 30, "completed"),
    ];
    let reduction = reduce(&stale_rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(
        scoped.outcome.as_ref().unwrap().state,
        crate::work_summary::OutcomeState::Completed
    );
    assert_eq!(scoped.verification_status, VerificationStatus::Stale);
    assert_eq!(scoped.latest_checks.len(), 1);
    assert!(scoped.latest_checks[0].stale);
    assert!(!scoped.latest_checks[0].ordering_unknown);
    assert_eq!(scoped.latest_checks[0].changes_after.len(), 1);
    assert_fact(&scoped.latest_checks[0].changes_after[0], "edit-after", 20);
    assert_eq!(scoped.changes_after_checks.len(), 1);
    let pair = &scoped.changes_after_checks[0];
    assert_eq!(pair.check.check, "test");
    assert_eq!(pair.check_fact.event_id, "pass-before");
    assert_eq!(pair.change.event_id, "edit-after");
    assert_eq!(pair.change_kind, ChangeKind::ReportedEdit);
    assert!(pair.stale);
    assert!(
        scoped
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "pass-before")
    );
    assert!(
        scoped
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "edit-after")
    );

    // A reported patch change also invalidates an earlier pass.
    let patch_rows = vec![
        check("lint-pass", 10, "lint", "passed"),
        change("patch-after", 20),
    ];
    let reduction = reduce(&patch_rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Stale);
    assert_eq!(scoped.changes_after_checks.len(), 1);
    assert_eq!(
        scoped.changes_after_checks[0].change_kind,
        ChangeKind::ReportedTarget
    );
    assert!(scoped.changes_after_checks[0].stale);

    // A later pass after the edit restores current verification.
    let fresh_rows = vec![
        check("pass-before", 10, "test", "passed"),
        edit("edit-after", 20),
        check("pass-after-edit", 30, "test", "passed"),
        lifecycle("end", 40, "completed"),
    ];
    let reduction = reduce(&fresh_rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.checks_total, SummaryValue::Known(2));
    assert_eq!(scoped.latest_checks.len(), 1);
    assert_eq!(scoped.latest_checks[0].fact.event_id, "pass-after-edit");
    assert!(!scoped.latest_checks[0].stale);
    assert!(scoped.changes_after_checks.is_empty());
    assert!(
        scoped
            .checks
            .iter()
            .any(|check| check.fact.event_id == "pass-before")
    );
    assert!(
        scoped
            .checks
            .iter()
            .any(|check| check.fact.event_id == "pass-after-edit")
    );
}

#[test]
fn v2_e04_kernel_failed_stays_visible_on_completion() {
    let rows = vec![
        check("test-fail", 10, "test", "failed"),
        lifecycle("end", 20, "completed"),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(
        scoped.outcome.as_ref().unwrap().state,
        crate::work_summary::OutcomeState::Completed
    );
    assert_eq!(scoped.verification_status, VerificationStatus::Failed);
    assert_eq!(scoped.checks_total, SummaryValue::Known(1));
    assert_eq!(scoped.failed_checks, SummaryValue::Known(1));
    assert_eq!(scoped.latest_checks[0].result, CheckResult::Failed);
    assert_eq!(scoped.failures.len(), 1);
    assert_eq!(scoped.failures[0].kind, FailureKind::CheckFailed);
    assert_fact(&scoped.failures[0].fact, "test-fail", 10);
    assert!(
        scoped
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "test-fail")
    );

    // A later retry pass changes current status, but the failed fact stays
    // visible in checks, failed count, failures and evidence references.
    let retried = vec![
        check("test-fail", 10, "test", "failed"),
        check("test-pass", 15, "test", "passed"),
        lifecycle("end", 20, "completed"),
    ];
    let reduction = reduce(&retried);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.checks_total, SummaryValue::Known(2));
    assert_eq!(scoped.failed_checks, SummaryValue::Known(1));
    assert_eq!(scoped.checks.len(), 2);
    assert_eq!(scoped.checks[0].result, CheckResult::Failed);
    assert_eq!(scoped.latest_checks[0].fact.event_id, "test-pass");
    assert_eq!(scoped.failures.len(), 1);
    assert_eq!(scoped.failures[0].fact.event_id, "test-fail");
    assert!(
        scoped
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "test-fail")
    );

    // Separate categories do not erase another category's failure.
    let separate = vec![
        check("lint-fail", 10, "lint", "failed"),
        check("test-pass", 15, "test", "passed"),
        lifecycle("end", 20, "completed"),
    ];
    let reduction = reduce(&separate);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Failed);
    assert_eq!(scoped.failed_checks, SummaryValue::Known(1));
    assert_eq!(scoped.latest_checks.len(), 2);

    // Failed checks are not converted to stale passes by later edits.
    let failed_then_edit = vec![
        check("test-fail", 10, "test", "failed"),
        edit("edit-after", 20),
        lifecycle("end", 30, "completed"),
    ];
    let reduction = reduce(&failed_then_edit);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Failed);
    assert_eq!(scoped.changes_after_checks.len(), 1);
    assert!(!scoped.changes_after_checks[0].stale);
    assert!(!scoped.latest_checks[0].stale);
}

#[test]
fn v2_e04_kernel_scope_exact_and_revision_ordering() {
    let rows = vec![
        check("base-pass", 10, "test", "passed"),
        edit("base-edit-before", 8),
        with_source(check("source-fail", 30, "test", "failed"), OTHER_SOURCE),
        with_session(
            check("session-fail", 31, "test", "failed"),
            Some(OTHER_SESSION),
        ),
        with_worker(
            check("worker-fail", 32, "test", "failed"),
            Some(OTHER_WORKER),
        ),
        with_turn(check("turn-fail", 33, "test", "failed"), Some(OTHER_TURN)),
        with_worker(edit("worker-edit-after", 34), Some(OTHER_WORKER)),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("base scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.checks.len(), 1);
    assert_eq!(scoped.latest_checks[0].fact.event_id, "base-pass");
    assert!(scoped.changes_after_checks.is_empty());
    for fact in &scoped.evidence_refs {
        assert_eq!(fact.source_id.as_str(), SOURCE);
        assert_eq!(fact.session_id.as_deref(), Some(SESSION));
        assert_eq!(fact.worker_id.as_deref(), Some(WORKER));
        assert_eq!(fact.turn_id.as_deref(), Some(TURN));
    }
    assert!(reduction.scopes.len() >= 5);

    // Workerless and missing-turn scopes stay distinct from named scopes.
    let workerless = vec![
        with_worker(check("workerless-fail", 20, "test", "failed"), None),
        with_turn(check("turnless-pass", 21, "test", "passed"), None),
        check("named-pass", 10, "test", "passed"),
    ];
    let reduction = reduce(&workerless);
    let named = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("named scope");
    assert_eq!(named.verification_status, VerificationStatus::Passed);
    assert_eq!(named.latest_checks[0].fact.event_id, "named-pass");
    let workerless_scope = reduction
        .scope(&scope(SOURCE, SESSION, None, Some(TURN)))
        .expect("workerless scope");
    assert_eq!(
        workerless_scope.verification_status,
        VerificationStatus::Failed
    );
    assert_eq!(
        workerless_scope.latest_checks[0].fact.event_id,
        "workerless-fail"
    );
    let turnless_scope = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), None))
        .expect("turnless scope");
    assert_eq!(
        turnless_scope.verification_status,
        VerificationStatus::Passed
    );
    assert_eq!(
        turnless_scope.latest_checks[0].fact.event_id,
        "turnless-pass"
    );

    // Check categories are anchored independently.
    let categories = vec![
        check("test-pass", 10, "test", "passed"),
        check("lint-fail", 11, "lint", "failed"),
    ];
    let reduction = reduce(&categories);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Failed);
    assert_eq!(scoped.latest_checks.len(), 2);
    assert!(scoped.latest_checks.iter().any(|check| {
        check.key.check == "test"
            && check.result == CheckResult::Passed
            && check.fact.event_id == "test-pass"
    }));
    assert!(scoped.latest_checks.iter().any(|check| {
        check.key.check == "lint"
            && check.result == CheckResult::Failed
            && check.fact.event_id == "lint-fail"
    }));

    // Newest revision of one source event replaces its earlier result before
    // failures, counts and status are derived.
    let corrected = vec![
        check("corrected-check", 10, "test", "failed"),
        check_rev("corrected-check", 1, 12, "test", "passed"),
    ];
    let reduction = reduce(&corrected);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.checks.len(), 1);
    assert_eq!(scoped.checks[0].fact.revision, 1);
    assert_eq!(scoped.checks_total, SummaryValue::Known(1));
    assert_eq!(scoped.failed_checks, SummaryValue::Known(0));
    assert!(scoped.failures.is_empty());

    // A correction moving scope does not leave a stale failure or check behind.
    let moved = vec![
        check("moving-check", 10, "test", "passed"),
        with_session(
            check_rev("moving-check", 1, 12, "test", "failed"),
            Some(OTHER_SESSION),
        ),
    ];
    let reduction = reduce(&moved);
    assert!(
        reduction
            .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
            .is_none()
    );
    let moved_scope = reduction
        .scope(&scope(SOURCE, OTHER_SESSION, Some(WORKER), Some(TURN)))
        .expect("corrected scope");
    assert_eq!(moved_scope.verification_status, VerificationStatus::Failed);
    assert_eq!(moved_scope.latest_checks[0].fact.revision, 1);

    // Unanchored checks stay unbound and never enter a named scope.
    let mut source_scoped = check("source-scoped", 20, "test", "passed");
    source_scoped.identity = ObservationIdentity::source();
    let mut missing_session = check("missing-session", 21, "test", "passed");
    missing_session.identity.session_id = None;
    let empty_category = check("empty-category", 22, "", "passed");
    let unbound = vec![
        check("named-pass", 10, "test", "passed"),
        source_scoped,
        missing_session,
        empty_category,
    ];
    let reduction = reduce(&unbound);
    assert_eq!(reduction.unbound_checks.len(), 3);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("named scope");
    assert_eq!(scoped.checks_total, SummaryValue::Known(1));
    assert_eq!(scoped.latest_checks.len(), 1);
    assert_eq!(scoped.latest_checks[0].fact.event_id, "named-pass");
    assert!(
        reduction
            .unbound_checks
            .iter()
            .any(|fact| fact.event_id == "source-scoped")
    );
    assert!(
        reduction
            .unbound_checks
            .iter()
            .any(|fact| fact.event_id == "missing-session")
    );
    assert!(
        reduction
            .unbound_checks
            .iter()
            .any(|fact| fact.event_id == "empty-category")
    );
}

#[test]
fn v2_e04_kernel_ordering_missing_time_and_unknown_results() {
    // Same timestamp does not prove the edit is later.
    let same_time = vec![check("pass", 10, "test", "passed"), edit("edit", 10)];
    let reduction = reduce(&same_time);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert!(!scoped.latest_checks[0].stale);
    assert!(!scoped.latest_checks[0].ordering_unknown);
    assert!(scoped.changes_after_checks.is_empty());

    // A check without recorded time cannot prove freshness against an edit.
    let timeless_check = vec![check("timeless", 0, "test", "passed"), edit("edit", 20)];
    let reduction = reduce(&timeless_check);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Unknown);
    assert!(scoped.latest_checks[0].ordering_unknown);
    assert!(!scoped.latest_checks[0].stale);
    assert!(scoped.latest_checks[0].changes_after.is_empty());
    assert_eq!(scoped.latest_checks[0].fact.observed_at_unix_ns, None);

    // A timeless edit also prevents proof of ordering after a known pass.
    let timeless_edit = vec![
        check("pass", 10, "test", "passed"),
        edit("timeless-edit", 0),
    ];
    let reduction = reduce(&timeless_edit);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Unknown);
    assert!(scoped.latest_checks[0].ordering_unknown);

    // Without any visible change the same timeless check stays an explicit pass.
    let pass_only = vec![check("timeless", 0, "test", "passed")];
    let reduction = reduce(&pass_only);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert!(!scoped.latest_checks[0].ordering_unknown);

    // Multiple later changes are all linked as changes after the check.
    let multiple = vec![
        check("pass", 10, "test", "passed"),
        edit("edit-1", 20),
        change("change-2", 30),
    ];
    let reduction = reduce(&multiple);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Stale);
    assert_eq!(scoped.latest_checks[0].changes_after.len(), 2);
    assert_eq!(scoped.changes_after_checks.len(), 2);
    assert_eq!(
        scoped.changes_after_checks[0].change_kind,
        ChangeKind::ReportedEdit
    );
    assert_eq!(
        scoped.changes_after_checks[1].change_kind,
        ChangeKind::ReportedTarget
    );

    // Unknown result, unavailable exit code or unrelated success stays unknown.
    let unknown = vec![
        edit("edit", 10),
        check("check-unknown", 20, "test", "unknown"),
        check("check-unavailable", 25, "lint", "unavailable"),
        tool_success("unrelated-success", 26, "shell"),
        assistant("assistant-text", 27),
    ];
    let reduction = reduce(&unknown);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Unknown);
    assert_eq!(scoped.checks_total, SummaryValue::Known(2));
    assert_eq!(scoped.failed_checks, SummaryValue::Known(0));
    assert!(scoped.checks.iter().any(|check| {
        check.fact.event_id == "check-unknown" && check.result == CheckResult::Unknown
    }));
    assert!(scoped.checks.iter().any(|check| {
        check.fact.event_id == "check-unavailable" && check.result == CheckResult::Unknown
    }));
    // A passing category plus an unknown category stays unknown, not all-clear.
    let mixed = vec![
        check("test-pass", 10, "test", "passed"),
        check("lint-unknown", 20, "lint", "unknown"),
    ];
    let reduction = reduce(&mixed);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Unknown);
    assert_eq!(scoped.latest_checks.len(), 2);
}

#[test]
fn v2_e04_kernel_pending_exact_resolution_only() {
    let request_a = "a".repeat(64);
    let request_b = "b".repeat(64);
    let request_c = "c".repeat(64);
    let rows = vec![
        request(
            "ask-a",
            10,
            &request_a,
            NativeRequestKind::Approval,
            NativeRequestState::Requested,
        ),
        tool_success("shell-success", 12, "shell"),
        assistant("assistant-note", 13),
        lifecycle("still-running", 14, "running"),
        request(
            "ask-b",
            16,
            &request_b,
            NativeRequestKind::UserInput,
            NativeRequestState::Requested,
        ),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.pending_requests.len(), 2);
    assert!(scoped.pending_requests.iter().all(|wait| wait.is_pending()));
    assert_eq!(scoped.pending_requests[0].kind, NativeRequestKind::Approval);
    assert_eq!(
        scoped.pending_requests[0].reason,
        PendingRequestReason::Approval
    );
    assert_fact(&scoped.pending_requests[0].fact, "ask-a", 10);
    assert_eq!(
        scoped.pending_requests[1].reason,
        PendingRequestReason::UserInput
    );
    assert_fact(&scoped.pending_requests[1].fact, "ask-b", 16);
    assert!(
        scoped
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "ask-a")
    );
    assert!(
        scoped
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "ask-b")
    );

    // Adversarial unrelated events never resolve the waits:
    let mut adversarial = rows.clone();
    adversarial.push(decision("other-worker-decision", 20, Some(&request_a)));
    let mut other_scope_decision = adversarial.pop().unwrap();
    other_scope_decision.identity.worker_id = Some(OTHER_WORKER.into());
    adversarial.push(other_scope_decision);

    let mut other_turn_decision = decision("other-turn-decision", 21, Some(&request_a));
    other_turn_decision.identity.turn_id = Some(OTHER_TURN.into());
    adversarial.push(other_turn_decision);

    adversarial.push(with_source(
        decision("other-source-decision", 22, Some(&request_a)),
        OTHER_SOURCE,
    ));

    adversarial.push(decision("no-id-decision", 23, None));
    adversarial.push(decision("unrelated-decision", 24, Some(&request_c)));
    adversarial.push(request(
        "close-a-wrong-kind",
        25,
        &request_a,
        NativeRequestKind::UserInput,
        NativeRequestState::Closed,
    ));
    let mut wrong_scope_close = request(
        "close-a-wrong-scope",
        26,
        &request_a,
        NativeRequestKind::Approval,
        NativeRequestState::Closed,
    );
    wrong_scope_close.identity.worker_id = Some(OTHER_WORKER.into());
    adversarial.push(wrong_scope_close);
    adversarial.push(with_turn(
        lifecycle("other-turn-end", 27, "completed"),
        Some(OTHER_TURN),
    ));
    adversarial.push(with_source(
        lifecycle("other-source-end", 28, "failed"),
        OTHER_SOURCE,
    ));
    adversarial.push(tool_success("file-success", 29, "file"));
    let reduction = reduce(&adversarial);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.pending_requests.len(), 2);
    assert!(scoped.pending_requests.iter().all(|wait| wait.is_pending()));
    assert!(
        scoped
            .pending_requests
            .iter()
            .all(|wait| wait.resolution.is_none())
    );

    // Positive control: matching permission decision resolves only exact A.
    let mut decided = rows.clone();
    decided.push(decision("allow-a", 30, Some(&request_a)));
    let reduction = reduce(&decided);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.pending_requests.len(), 2);
    let wait_a = scoped
        .pending_requests
        .iter()
        .find(|wait| wait.fact.event_id == "ask-a")
        .expect("wait a");
    let resolution = wait_a.resolution.as_ref().expect("resolved a");
    assert_eq!(resolution.kind, WaitResolutionKind::PermissionDecision);
    assert_fact(&resolution.fact, "allow-a", 30);
    let wait_b = scoped
        .pending_requests
        .iter()
        .find(|wait| wait.fact.event_id == "ask-b")
        .expect("wait b");
    assert!(wait_b.is_pending());

    // Positive control: exact matching request closure resolves A.
    let mut closed = rows.clone();
    closed.push(request(
        "close-a",
        30,
        &request_a,
        NativeRequestKind::Approval,
        NativeRequestState::Closed,
    ));
    let reduction = reduce(&closed);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    let wait_a = scoped
        .pending_requests
        .iter()
        .find(|wait| wait.fact.event_id == "ask-a")
        .unwrap();
    let resolution = wait_a.resolution.as_ref().expect("request closed");
    assert_eq!(resolution.kind, WaitResolutionKind::RequestClosed);
    assert_fact(&resolution.fact, "close-a", 30);
    assert!(
        scoped
            .pending_requests
            .iter()
            .any(|wait| wait.fact.event_id == "ask-b" && wait.is_pending())
    );

    // Positive control: authoritative terminal end resolves all waits in the
    // exact scope and records its own separate outcome.
    let mut ended = rows.clone();
    ended.push(lifecycle("turn-end", 30, "completed"));
    let reduction = reduce(&ended);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.pending_requests.len(), 2);
    for wait in &scoped.pending_requests {
        let resolution = wait.resolution.as_ref().expect("ended wait");
        assert_eq!(resolution.kind, WaitResolutionKind::AuthoritativeTurnEnd);
        assert_fact(&resolution.fact, "turn-end", 30);
    }
    assert_eq!(
        scoped.outcome.as_ref().unwrap().state,
        crate::work_summary::OutcomeState::Completed
    );

    // A resolution recorded before the request cannot clear a later wait.
    let before = vec![
        decision("decision-before", 5, Some(&request_a)),
        request(
            "ask-a",
            10,
            &request_a,
            NativeRequestKind::Approval,
            NativeRequestState::Requested,
        ),
        request(
            "close-before",
            6,
            &request_c,
            NativeRequestKind::Approval,
            NativeRequestState::Closed,
        ),
        lifecycle("end-before", 7, "completed"),
    ];
    let reduction = reduce(&before);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert!(scoped.pending_requests.iter().all(|wait| wait.is_pending()));
    assert_eq!(scoped.pending_requests.len(), 1);
    assert_eq!(scoped.pending_requests[0].fact.event_id, "ask-a");
}

#[test]
fn v2_e04_kernel_failures_and_coverage_bounds() {
    let rows = vec![
        lifecycle("start", 10, "running"),
        lifecycle_reason("failed-once", 12, "failed", "synthetic_failure"),
        lifecycle("resumed", 14, "running"),
        lifecycle_reason("interrupted-once", 16, "interrupted", "user_abort"),
        lifecycle("end", 18, "completed"),
        base(
            "diagnostic-error",
            0,
            19,
            ObservationKind::Diagnostic {
                code: "synthetic_error".into(),
                severity: "error".into(),
            },
        ),
        base(
            "diagnostic-warning",
            0,
            19,
            ObservationKind::Diagnostic {
                code: "synthetic_warning".into(),
                severity: "warning".into(),
            },
        ),
        check("check-fail", 20, "test", "failed"),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(
        scoped.outcome.as_ref().unwrap().state,
        crate::work_summary::OutcomeState::Completed
    );
    let kinds: Vec<_> = scoped.failures.iter().map(|failure| failure.kind).collect();
    assert_eq!(
        kinds,
        vec![
            FailureKind::TurnFailed,
            FailureKind::TurnInterrupted,
            FailureKind::DiagnosticError,
            FailureKind::CheckFailed,
        ]
    );
    assert!(
        scoped
            .failures
            .iter()
            .any(|failure| failure.fact.event_id == "failed-once")
    );
    assert!(
        scoped
            .failures
            .iter()
            .any(|failure| failure.fact.event_id == "interrupted-once")
    );
    assert!(
        scoped
            .failures
            .iter()
            .any(|failure| failure.fact.event_id == "diagnostic-error")
    );
    assert!(
        !scoped
            .failures
            .iter()
            .any(|failure| failure.fact.event_id == "diagnostic-warning")
    );

    // 40 checks: bounded list keeps the latest 32, exact counts stay known on a
    // complete page, and a later edit makes the latest pass stale.
    let mut bounded_rows = Vec::new();
    for index in 0..40_u64 {
        let result = if index == 5 { "failed" } else { "passed" };
        bounded_rows.push(check(
            &format!("check-{index:02}"),
            index + 1,
            "test",
            result,
        ));
    }
    bounded_rows.push(edit("edit-after-all", 100));
    let reduction = reduce(&bounded_rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.checks.len(), 32);
    assert!(scoped.checks_truncated);
    assert_eq!(scoped.checks[0].fact.event_id, "check-08");
    assert_eq!(scoped.checks[31].fact.event_id, "check-39");
    assert_eq!(scoped.checks_total, SummaryValue::Known(40));
    assert_eq!(scoped.failed_checks, SummaryValue::Known(1));
    assert_eq!(scoped.verification_status, VerificationStatus::Stale);
    assert!(scoped.coverage.is_partial());
    assert!(
        scoped
            .coverage
            .has_reason(crate::work_summary::CoverageReason::CollectionLimitReached)
    );
    assert!(!scoped.coverage.page_truncated);

    // Truncated page loses exact totals but keeps visible bounded evidence and
    // explicit partial coverage flags.
    let truncated = reduce_verification_outcomes(
        &refs(&bounded_rows),
        Some(ReadSnapshot::from(SNAPSHOT)),
        true,
    );
    let scoped = truncated
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.checks.len(), 32);
    assert!(scoped.checks_truncated);
    assert_eq!(scoped.checks_total, SummaryValue::Unknown);
    assert_eq!(scoped.failed_checks, SummaryValue::Unknown);
    assert_eq!(scoped.verification_status, VerificationStatus::Stale);
    assert!(scoped.coverage.is_partial());
    assert!(scoped.coverage.page_truncated);
    assert!(
        scoped
            .coverage
            .has_reason(crate::work_summary::CoverageReason::EarlierObservationsOmitted)
    );
    assert!(
        scoped
            .coverage
            .has_reason(crate::work_summary::CoverageReason::CollectionLimitReached)
    );

    // Evidence references are capped with an explicit truncation flag.
    let mut many_rows = Vec::new();
    for index in 0..150_u64 {
        many_rows.push(edit(&format!("edit-{index:03}"), index + 1));
    }
    many_rows.push(check("final-pass", 500, "test", "passed"));
    let reduction = reduce(&many_rows);
    let scoped = reduction
        .scope(&scope(SOURCE, SESSION, Some(WORKER), Some(TURN)))
        .expect("scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(
        scoped.evidence_refs.len(),
        crate::work_summary::MAX_WORK_SUMMARY_FACTS
    );
    assert!(scoped.coverage.evidence_refs_truncated);
    assert!(
        scoped
            .coverage
            .has_reason(crate::work_summary::CoverageReason::CollectionLimitReached)
    );
    assert!(
        scoped
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "final-pass")
    );
}
