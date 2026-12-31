use super::*;
use crate::evidence_contracts::{
    CaptureClass, CaptureClassCoverage, CaptureCoverage, CaptureReason, CaptureScope, CaptureState,
};
use crate::native_review::NativeRequestKind;
use crate::work_summary::{
    ActionResult, ActionSummary, ChangeEvidence, CheckFact, CheckResult, CoverageReason,
    CoverageState, EvidenceCoverage, FactRef, OutcomeSummary, PendingRequestReason,
    PendingRequestSummary, RecordedLifecycle, ReportedChangeFact, ReportedChangesSummary,
    SourceSessionKey, SourceSessionSummary, SummaryValue, TurnWorkerKey, TurnWorkerSummary,
    VerificationStatus, VerificationSummary, WORK_SUMMARY_CONTRACT_VERSION, WorkActionKind,
    WorkSummary, WorkSummaryScope,
};
use crate::{ExtensionId, ReadSnapshot};

const SOURCE: &str = "harness.synthetic-exception-a";
const OTHER_SOURCE: &str = "harness.synthetic-exception-b";
const SESSION: &str = "session-shared-exception";
const TURN: &str = "turn-shared-exception";
const WORKER: &str = "worker-a";
const SNAPSHOT: u64 = 7;

fn source(value: &str) -> ExtensionId {
    ExtensionId::parse(value).expect("synthetic source id")
}

#[allow(clippy::too_many_arguments)]
fn fact(
    source_id: &str,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    operation_id: Option<&str>,
    event_id: &str,
    revision: u32,
    at: u64,
) -> FactRef {
    FactRef {
        source_id: source(source_id),
        session_id: Some(session_id.to_owned()),
        worker_id: worker_id.map(str::to_owned),
        turn_id: turn_id.map(str::to_owned),
        operation_id: operation_id.map(str::to_owned),
        event_id: event_id.to_owned(),
        revision,
        observed_at_unix_ns: (at != 0).then_some(at),
        snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
    }
}

fn complete_coverage() -> EvidenceCoverage {
    EvidenceCoverage {
        state: CoverageState::Complete,
        page_truncated: false,
        collection_truncated: false,
        retained_observations: Some(1),
        receipt_sequence: Some(1),
        snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
        reasons: Vec::new(),
    }
}

fn summary(
    source_id: &str,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> WorkSummary {
    let turn_worker = (worker_id.is_some() || turn_id.is_some()).then(|| TurnWorkerKey {
        worker_id: worker_id.map(str::to_owned),
        turn_id: turn_id.map(str::to_owned),
    });
    WorkSummary {
        contract_version: WORK_SUMMARY_CONTRACT_VERSION,
        scope: WorkSummaryScope {
            source_session: SourceSessionKey {
                source_id: source(source_id),
                session_id: session_id.to_owned(),
            },
            turn_worker,
            snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
        },
        task: SummaryValue::Unknown,
        source_session: SourceSessionSummary {
            recorded_state: SummaryValue::Unknown,
            relationship: SummaryValue::Absent,
            updated_at_unix_ns: None,
        },
        turn_worker: SummaryValue::Unknown,
        latest_action: SummaryValue::Unknown,
        pending_request: SummaryValue::Unknown,
        reported_changes: SummaryValue::Unknown,
        verification: SummaryValue::Unknown,
        outcome: SummaryValue::Unknown,
        usage: SummaryValue::Unknown,
        evidence_refs: Vec::new(),
        evidence_coverage: complete_coverage(),
    }
}

fn set_outcome(
    summary: &mut WorkSummary,
    state: OutcomeState,
    reason_code: Option<&str>,
    fact: FactRef,
) {
    summary.outcome = SummaryValue::Known(OutcomeSummary {
        state,
        reason_code: reason_code.map(str::to_owned),
        fact,
    });
}

fn set_pending(
    summary: &mut WorkSummary,
    reason: PendingRequestReason,
    kind: Option<NativeRequestKind>,
    seen: Option<bool>,
    fact: FactRef,
) {
    summary.pending_request = SummaryValue::Known(PendingRequestSummary {
        kind,
        reason,
        seen,
        fact,
    });
}

fn check(category: &str, result: CheckResult, fact: FactRef) -> CheckFact {
    CheckFact {
        category: category.to_owned(),
        result,
        fact,
    }
}

fn set_verification(
    summary: &mut WorkSummary,
    status: VerificationStatus,
    checks: Vec<CheckFact>,
    checks_truncated: bool,
) {
    let failed = checks
        .iter()
        .filter(|check| check.result == CheckResult::Failed)
        .count() as u64;
    summary.verification = SummaryValue::Known(VerificationSummary {
        status,
        checks_total: SummaryValue::Known(checks.len() as u64),
        failed_checks: SummaryValue::Known(failed),
        checks,
        checks_truncated,
    });
}

fn set_changes(summary: &mut WorkSummary, facts: Vec<FactRef>) {
    let records: Vec<ReportedChangeFact> = facts
        .into_iter()
        .map(|fact| ReportedChangeFact {
            evidence: ChangeEvidence::ReportedEdit,
            added: SummaryValue::Known(1),
            updated: SummaryValue::Known(0),
            deleted: SummaryValue::Known(0),
            moved: SummaryValue::Known(0),
            files: SummaryValue::NotApplicable,
            fact,
        })
        .collect();
    summary.reported_changes = SummaryValue::Known(ReportedChangesSummary {
        records_total: SummaryValue::Known(records.len() as u64),
        added: SummaryValue::Known(records.len() as u64),
        updated: SummaryValue::Known(0),
        deleted: SummaryValue::Known(0),
        moved: SummaryValue::Known(0),
        reported_targets: SummaryValue::NotApplicable,
        records,
        records_truncated: false,
    });
}

fn set_action(
    summary: &mut WorkSummary,
    kind: WorkActionKind,
    result: ActionResult,
    label: &str,
    fact: FactRef,
) {
    summary.latest_action = SummaryValue::Known(ActionSummary {
        kind,
        result,
        label: label.to_owned(),
        fact,
    });
}

fn set_summary_coverage(
    summary: &mut WorkSummary,
    state: CoverageState,
    reasons: Vec<CoverageReason>,
) {
    summary.evidence_coverage.state = state;
    summary.evidence_coverage.reasons = reasons;
}

#[allow(clippy::too_many_arguments)]
fn capture_coverage(
    source_id: &str,
    session_id: Option<&str>,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    state: CaptureState,
    evidence_state: CoverageState,
    classes: Vec<CaptureClassCoverage>,
    reasons: Vec<CaptureReason>,
) -> CaptureCoverage {
    CaptureCoverage {
        scope: CaptureScope {
            source_id: source(source_id),
            session_id: session_id.map(str::to_owned),
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
        },
        state,
        evidence: EvidenceCoverage {
            state: evidence_state,
            page_truncated: evidence_state == CoverageState::Partial,
            collection_truncated: evidence_state == CoverageState::Partial,
            retained_observations: Some(2),
            receipt_sequence: Some(2),
            snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
            reasons: if evidence_state == CoverageState::Partial {
                vec![CoverageReason::EarlierObservationsOmitted]
            } else {
                Vec::new()
            },
        },
        classes,
        classes_truncated: false,
        reasons,
    }
}

fn class_coverage(
    class: CaptureClass,
    state: CaptureState,
    observed: SummaryValue<u64>,
    expected: SummaryValue<u64>,
    reasons: Vec<CaptureReason>,
) -> CaptureClassCoverage {
    CaptureClassCoverage {
        class,
        state,
        observed,
        expected,
        reasons,
    }
}

fn kinds(result: &ExceptionReduction) -> Vec<ExceptionKind> {
    result
        .candidates
        .iter()
        .map(|candidate| candidate.kind)
        .collect()
}

#[test]
fn categories_stay_separate_and_running_agent_sorts_first() {
    let mut running = summary(
        SOURCE,
        "session-running",
        Some("worker-running"),
        Some("turn-running"),
    );
    set_outcome(
        &mut running,
        OutcomeState::Running,
        None,
        fact(
            SOURCE,
            "session-running",
            Some("worker-running"),
            Some("turn-running"),
            None,
            "outcome-running",
            0,
            40,
        ),
    );

    let mut pending = summary(
        SOURCE,
        "session-request",
        Some("worker-request"),
        Some("turn-request"),
    );
    set_pending(
        &mut pending,
        PendingRequestReason::Approval,
        Some(NativeRequestKind::Approval),
        Some(false),
        fact(
            SOURCE,
            "session-request",
            Some("worker-request"),
            Some("turn-request"),
            None,
            "pending-request",
            2,
            30,
        ),
    );

    let mut completed = summary(
        SOURCE,
        "session-done",
        Some("worker-done"),
        Some("turn-done"),
    );
    set_outcome(
        &mut completed,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            "session-done",
            Some("worker-done"),
            Some("turn-done"),
            None,
            "outcome-done",
            0,
            20,
        ),
    );

    let mut partial = summary(
        SOURCE,
        "session-partial",
        Some("worker-partial"),
        Some("turn-partial"),
    );
    set_summary_coverage(
        &mut partial,
        CoverageState::Partial,
        vec![CoverageReason::EarlierObservationsOmitted],
    );

    let result = reduce_exception_candidates(&[pending, partial, completed, running], &[], false);

    assert_eq!(
        kinds(&result),
        vec![
            ExceptionKind::AgentRunning,
            ExceptionKind::PendingRequest,
            ExceptionKind::AgentCompleted,
            ExceptionKind::IncompleteSummaryCoverage,
        ],
        "working stays first, then requests, review and collection health separately"
    );
    assert_eq!(
        result
            .candidates
            .iter()
            .map(|candidate| candidate.category)
            .collect::<Vec<_>>(),
        vec![
            ExceptionCategory::Working,
            ExceptionCategory::NeedsResponse,
            ExceptionCategory::ReadyForReview,
            ExceptionCategory::CollectionAttention,
        ]
    );
    for candidate in &result.candidates {
        assert_eq!(candidate.category, candidate.id.category);
        assert_eq!(candidate.kind.category(), candidate.category);
    }
    assert_eq!(
        result.candidates[0].detail,
        ExceptionDetail::Lifecycle {
            state: OutcomeState::Running
        }
    );
    assert_eq!(
        result.candidates[1].detail,
        ExceptionDetail::PendingRequest {
            reason: PendingRequestReason::Approval,
            kind: Some(NativeRequestKind::Approval),
            seen: Some(false),
        }
    );
    assert_eq!(
        result.candidates[2].detail,
        ExceptionDetail::Completed {
            verification: VerificationStatus::Unknown,
            checks_truncated: false,
        }
    );
    assert_eq!(result.candidates[3].detail, ExceptionDetail::Collection);
    assert!(result.coverage.is_partial());
    assert!(!result.coverage.is_exhausted());
    assert_eq!(result.coverage.summary_coverage_incomplete, 1);
    assert!(
        result
            .coverage
            .reasons
            .contains(&ExceptionCoverageReason::SummaryCoverageIncomplete)
    );
}

#[test]
fn terminal_and_recorded_failures_stay_distinct_without_inferred_cause() {
    let mut summary = summary(SOURCE, SESSION, Some(WORKER), Some(TURN));
    let outcome_fact = fact(
        SOURCE,
        SESSION,
        Some(WORKER),
        Some(TURN),
        None,
        "outcome-failed",
        1,
        50,
    );
    set_outcome(
        &mut summary,
        OutcomeState::Failed,
        None,
        outcome_fact.clone(),
    );
    set_verification(
        &mut summary,
        VerificationStatus::Failed,
        vec![check(
            "test",
            CheckResult::Failed,
            fact(
                SOURCE,
                SESSION,
                Some(WORKER),
                Some(TURN),
                None,
                "check-failed",
                0,
                40,
            ),
        )],
        false,
    );
    set_action(
        &mut summary,
        WorkActionKind::Command,
        ActionResult::Failed,
        "PRIVATE_COMMAND_LABEL_SENTINEL",
        fact(
            SOURCE,
            SESSION,
            Some(WORKER),
            Some(TURN),
            None,
            "tool-failed",
            0,
            45,
        ),
    );

    let result = reduce_exception_candidates(&[summary], &[], false);
    assert_eq!(
        kinds(&result),
        vec![
            ExceptionKind::AgentFailed,
            ExceptionKind::RecordedToolFailed,
            ExceptionKind::RecordedCheckFailed,
        ],
        "ready-for-review items sort by latest recorded fact"
    );

    let terminal = &result.candidates[0];
    assert_eq!(
        terminal.detail,
        ExceptionDetail::Lifecycle {
            state: OutcomeState::Failed
        }
    );
    assert_eq!(terminal.recorded_reason, SummaryValue::Unknown);
    assert_eq!(
        terminal.evidence,
        vec![ExceptionEvidenceRef {
            kind: EvidenceReferenceKind::Outcome,
            fact: outcome_fact,
            role: EvidenceReferenceRole::Primary,
        }]
    );
    assert!(
        terminal.evidence[0]
            .scope()
            .is_some_and(|scope| scope.session_id == SESSION)
    );

    let tool = &result.candidates[1];
    assert_eq!(
        tool.detail,
        ExceptionDetail::RecordedToolFailed {
            action_kind: WorkActionKind::Command,
            result: ActionResult::Failed,
        }
    );
    assert_eq!(tool.evidence[0].kind, EvidenceReferenceKind::Failure);

    let check = &result.candidates[2];
    assert_eq!(
        check.detail,
        ExceptionDetail::RecordedCheckFailed {
            category: Some("test".into())
        }
    );
    assert_eq!(check.evidence[0].kind, EvidenceReferenceKind::Check);

    let rendered = format!("{result:?}");
    assert!(
        !rendered.contains("PRIVATE_COMMAND_LABEL_SENTINEL"),
        "action labels must not enter candidate metadata"
    );
}

#[test]
fn fail_pass_edit_with_completion_is_stale_and_superseded_failure_is_not_reported() {
    let mut summary = summary(SOURCE, SESSION, Some(WORKER), Some(TURN));
    let outcome_fact = fact(
        SOURCE,
        SESSION,
        Some(WORKER),
        Some(TURN),
        None,
        "done",
        0,
        40,
    );
    let failed_fact = fact(
        SOURCE,
        SESSION,
        Some(WORKER),
        Some(TURN),
        None,
        "test-failed",
        0,
        10,
    );
    let passed_fact = fact(
        SOURCE,
        SESSION,
        Some(WORKER),
        Some(TURN),
        None,
        "test-passed",
        0,
        20,
    );
    let edit_fact = fact(
        SOURCE,
        SESSION,
        Some(WORKER),
        Some(TURN),
        Some("edit-op"),
        "edit-after",
        0,
        30,
    );
    set_outcome(
        &mut summary,
        OutcomeState::Completed,
        None,
        outcome_fact.clone(),
    );
    set_verification(
        &mut summary,
        VerificationStatus::Stale,
        vec![
            check("test", CheckResult::Failed, failed_fact.clone()),
            check("test", CheckResult::Passed, passed_fact.clone()),
        ],
        false,
    );
    set_changes(&mut summary, vec![edit_fact.clone()]);

    let result = reduce_exception_candidates(&[summary.clone()], &[], false);
    assert_eq!(
        kinds(&result),
        vec![ExceptionKind::AgentCompletedWithStaleCheck]
    );
    let candidate = &result.candidates[0];
    assert_eq!(
        candidate.detail,
        ExceptionDetail::Completed {
            verification: VerificationStatus::Stale,
            checks_truncated: false,
        }
    );
    assert!(candidate.evidence.iter().any(|reference| {
        reference.fact == outcome_fact
            && reference.kind == EvidenceReferenceKind::Outcome
            && reference.role == EvidenceReferenceRole::Primary
    }));
    assert!(candidate.evidence.iter().any(|reference| {
        reference.fact == passed_fact
            && reference.kind == EvidenceReferenceKind::Check
            && reference.role == EvidenceReferenceRole::Supporting
    }));
    assert!(candidate.evidence.iter().any(|reference| {
        reference.fact == edit_fact
            && reference.kind == EvidenceReferenceKind::Change
            && reference.role == EvidenceReferenceRole::Context
    }));
    assert!(
        !candidate
            .evidence
            .iter()
            .any(|reference| { reference.fact == failed_fact }),
        "superseded failed attempt must not be promoted as a current recorded failure"
    );

    // Negative control: once the retry passes with no later change, the
    // superseded failure is not emitted and completion is not stale.
    let mut clean = summary.clone();
    clean.reported_changes = SummaryValue::Unknown;
    set_verification(
        &mut clean,
        VerificationStatus::Passed,
        vec![
            check(
                "test",
                CheckResult::Failed,
                fact(
                    SOURCE,
                    SESSION,
                    Some(WORKER),
                    Some(TURN),
                    None,
                    "test-failed",
                    0,
                    10,
                ),
            ),
            check(
                "test",
                CheckResult::Passed,
                fact(
                    SOURCE,
                    SESSION,
                    Some(WORKER),
                    Some(TURN),
                    None,
                    "test-passed",
                    0,
                    20,
                ),
            ),
        ],
        false,
    );
    let clean_result = reduce_exception_candidates(&[clean], &[], false);
    assert_eq!(kinds(&clean_result), vec![ExceptionKind::AgentCompleted]);
}

#[test]
fn completed_parent_and_failed_worker_reused_turn_never_merge() {
    let mut parent = summary(SOURCE, SESSION, None, Some("turn-reused"));
    set_outcome(
        &mut parent,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            SESSION,
            None,
            Some("turn-reused"),
            None,
            "parent-done",
            0,
            30,
        ),
    );

    let mut worker = summary(SOURCE, SESSION, Some("worker-b"), Some("turn-reused"));
    set_outcome(
        &mut worker,
        OutcomeState::Failed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some("worker-b"),
            Some("turn-reused"),
            None,
            "worker-failed",
            0,
            40,
        ),
    );

    let result = reduce_exception_candidates(&[parent, worker], &[], false);
    assert_eq!(
        kinds(&result),
        vec![ExceptionKind::AgentFailed, ExceptionKind::AgentCompleted]
    );
    let failed = &result.candidates[0];
    let completed = &result.candidates[1];
    assert_ne!(failed.id, completed.id);
    assert_eq!(failed.scope.worker_id.as_deref(), Some("worker-b"));
    assert_eq!(completed.scope.worker_id, None);
    assert_eq!(failed.scope.turn_id, completed.scope.turn_id);
    assert_eq!(
        completed.coverage,
        ExceptionCandidateCoverage::Summary {
            state: CoverageState::Complete,
            page_truncated: false,
            collection_truncated: false,
            reasons: Vec::new(),
        }
    );
}

#[test]
fn sibling_worker_passing_check_never_clears_other_worker_failure() {
    let mut passing = summary(SOURCE, SESSION, Some("worker-pass"), Some(TURN));
    let pass_fact = fact(
        SOURCE,
        SESSION,
        Some("worker-pass"),
        Some(TURN),
        None,
        "check-pass",
        0,
        20,
    );
    set_outcome(
        &mut passing,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some("worker-pass"),
            Some(TURN),
            None,
            "done-pass",
            0,
            30,
        ),
    );
    set_verification(
        &mut passing,
        VerificationStatus::Passed,
        vec![check("test", CheckResult::Passed, pass_fact.clone())],
        false,
    );

    let mut failing = summary(SOURCE, SESSION, Some("worker-fail"), Some(TURN));
    let fail_fact = fact(
        SOURCE,
        SESSION,
        Some("worker-fail"),
        Some(TURN),
        None,
        "check-fail",
        0,
        20,
    );
    set_outcome(
        &mut failing,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some("worker-fail"),
            Some(TURN),
            None,
            "done-fail",
            0,
            30,
        ),
    );
    set_verification(
        &mut failing,
        VerificationStatus::Failed,
        vec![check("test", CheckResult::Failed, fail_fact.clone())],
        false,
    );

    let result = reduce_exception_candidates(&[passing, failing], &[], false);
    let failing_check = result
        .candidates
        .iter()
        .find(|candidate| candidate.kind == ExceptionKind::RecordedCheckFailed)
        .expect("failed worker keeps its recorded check failure");
    assert_eq!(
        failing_check.scope.worker_id.as_deref(),
        Some("worker-fail")
    );
    assert_eq!(failing_check.evidence[0].fact, fail_fact);
    assert_eq!(
        failing_check.evidence[0].fact.worker_id.as_deref(),
        Some("worker-fail")
    );
    assert!(
        !result
            .candidates
            .iter()
            .any(|candidate| candidate.evidence[0].fact == pass_fact
                && candidate.kind == ExceptionKind::RecordedCheckFailed),
        "sibling passing check must not become or clear a failure"
    );
    let passing_completion = result
        .candidates
        .iter()
        .find(|candidate| {
            candidate.kind == ExceptionKind::AgentCompleted
                && candidate.scope.worker_id.as_deref() == Some("worker-pass")
        })
        .expect("passing worker completion");
    assert!(
        !passing_completion
            .evidence
            .iter()
            .any(|reference| reference.fact == fail_fact)
    );
}

#[test]
fn stale_running_lifecycle_never_emits_working_when_terminal_outcome_is_recorded() {
    let mut mixed = summary(SOURCE, SESSION, Some(WORKER), Some(TURN));
    let running_fact = fact(
        SOURCE,
        SESSION,
        Some(WORKER),
        Some(TURN),
        None,
        "stale-running",
        0,
        10,
    );
    mixed.source_session.recorded_state = SummaryValue::Known(RecordedLifecycle {
        state: "running".into(),
        reason_code: None,
    });
    mixed.turn_worker = SummaryValue::Known(TurnWorkerSummary {
        worker_id: Some(WORKER.into()),
        turn_id: Some(TURN.into()),
        recorded_turns: SummaryValue::Known(1),
        state: SummaryValue::Known(RecordedLifecycle {
            state: "running".into(),
            reason_code: None,
        }),
        latest_evidence: SummaryValue::Known(running_fact.clone()),
    });
    set_action(
        &mut mixed,
        WorkActionKind::Lifecycle,
        ActionResult::Started,
        "Turn started",
        running_fact,
    );
    set_outcome(
        &mut mixed,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some(WORKER),
            Some(TURN),
            None,
            "done",
            0,
            20,
        ),
    );

    let result = reduce_exception_candidates(&[mixed], &[], false);
    assert_eq!(kinds(&result), vec![ExceptionKind::AgentCompleted]);

    // Missing exact outcome evidence cannot be repaired from a session string:
    // a running source state alone produces no fact-anchored working candidate.
    let mut stale_only = summary(SOURCE, SESSION, None, None);
    stale_only.source_session.recorded_state = SummaryValue::Known(RecordedLifecycle {
        state: "running".into(),
        reason_code: None,
    });
    let empty = reduce_exception_candidates(&[stale_only], &[], false);
    assert!(empty.candidates.is_empty());
}

#[test]
fn recorded_reason_is_kept_or_explicitly_withheld_never_inferred() {
    let mut unknown = summary(SOURCE, "session-unknown-cause", Some(WORKER), Some(TURN));
    set_outcome(
        &mut unknown,
        OutcomeState::Failed,
        None,
        fact(
            SOURCE,
            "session-unknown-cause",
            Some(WORKER),
            Some(TURN),
            None,
            "failed-no-cause",
            0,
            10,
        ),
    );
    let result = reduce_exception_candidates(&[unknown], &[], false);
    assert_eq!(result.candidates[0].recorded_reason, SummaryValue::Unknown);
    assert_eq!(
        result.candidates[0].detail,
        ExceptionDetail::Lifecycle {
            state: OutcomeState::Failed
        }
    );

    let mut safe = summary(SOURCE, "session-safe-cause", Some(WORKER), Some(TURN));
    set_outcome(
        &mut safe,
        OutcomeState::Failed,
        Some("rate_limit"),
        fact(
            SOURCE,
            "session-safe-cause",
            Some(WORKER),
            Some(TURN),
            None,
            "failed-safe-cause",
            0,
            10,
        ),
    );
    let result = reduce_exception_candidates(&[safe], &[], false);
    let SummaryValue::Known(code) = &result.candidates[0].recorded_reason else {
        panic!("safe recorded reason stays known");
    };
    assert_eq!(code.as_str(), "rate_limit");

    let mut withheld = summary(SOURCE, "session-withheld-cause", Some(WORKER), Some(TURN));
    set_outcome(
        &mut withheld,
        OutcomeState::Failed,
        Some("PRIVATE/raw cause text"),
        fact(
            SOURCE,
            "session-withheld-cause",
            Some(WORKER),
            Some(TURN),
            None,
            "failed-withheld-cause",
            0,
            10,
        ),
    );
    let result = reduce_exception_candidates(&[withheld], &[], false);
    assert_eq!(result.candidates[0].recorded_reason, SummaryValue::Withheld);
    assert!(!format!("{result:?}").contains("PRIVATE/raw cause text"));
}

#[test]
fn stable_identity_uses_exact_scope_event_revision_and_never_task_title() {
    let mut left = summary(SOURCE, SESSION, Some(WORKER), Some(TURN));
    left.task = SummaryValue::Known(crate::work_summary::WorkTask {
        title: Some("PRIVATE_TITLE_LEFT".into()),
        origin: crate::work_summary::TaskOrigin::OperatorTask,
        reference: None,
        completed: Some(false),
        archived: Some(false),
    });
    set_outcome(
        &mut left,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some(WORKER),
            Some(TURN),
            None,
            "same-event",
            3,
            10,
        ),
    );

    let mut right = left.clone();
    right.task = SummaryValue::Known(crate::work_summary::WorkTask {
        title: Some("PRIVATE_TITLE_RIGHT".into()),
        origin: crate::work_summary::TaskOrigin::OperatorTask,
        reference: None,
        completed: Some(false),
        archived: Some(false),
    });

    let first = reduce_exception_candidates(&[left.clone(), right.clone()], &[], false);
    let reversed = reduce_exception_candidates(&[right, left], &[], false);
    assert_eq!(first.candidates.len(), 1, "same exact fact deduplicates");
    assert_eq!(first.candidates[0].id, reversed.candidates[0].id);
    assert!(!format!("{first:?}").contains("PRIVATE_TITLE"));

    let mut other_source = summary(OTHER_SOURCE, SESSION, Some(WORKER), Some(TURN));
    set_outcome(
        &mut other_source,
        OutcomeState::Completed,
        None,
        fact(
            OTHER_SOURCE,
            SESSION,
            Some(WORKER),
            Some(TURN),
            None,
            "same-event",
            3,
            10,
        ),
    );
    let mut other_worker = summary(SOURCE, SESSION, Some("worker-b"), Some(TURN));
    set_outcome(
        &mut other_worker,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some("worker-b"),
            Some(TURN),
            None,
            "same-event",
            3,
            10,
        ),
    );
    let mut other_revision = summary(SOURCE, SESSION, Some(WORKER), Some(TURN));
    set_outcome(
        &mut other_revision,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some(WORKER),
            Some(TURN),
            None,
            "same-event",
            4,
            10,
        ),
    );
    let mut other_turn = summary(SOURCE, SESSION, Some(WORKER), Some("turn-other"));
    set_outcome(
        &mut other_turn,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some(WORKER),
            Some("turn-other"),
            None,
            "same-event",
            3,
            10,
        ),
    );
    let distinct = reduce_exception_candidates(
        &[other_source, other_worker, other_revision, other_turn],
        &[],
        false,
    );
    assert_eq!(distinct.candidates.len(), 4);
    let ids: BTreeSet<_> = distinct
        .candidates
        .iter()
        .map(|candidate| candidate.id.clone())
        .collect();
    assert_eq!(ids.len(), 4);
    assert!(ids.iter().all(|id| id != &first.candidates[0].id));
    assert!(
        ids.iter()
            .any(|id| id.scope.source_id.as_str() == OTHER_SOURCE)
    );
    assert!(
        ids.iter()
            .any(|id| id.scope.worker_id.as_deref() == Some("worker-b"))
    );
    assert!(ids.iter().any(|id| {
        matches!(
            &id.anchor,
            ExceptionIdentityAnchor::Fact { revision: 4, .. }
        )
    }));
    assert!(
        ids.iter()
            .any(|id| id.scope.turn_id.as_deref() == Some("turn-other"))
    );
}

#[test]
fn interrupted_lifecycle_and_page_truncation_are_explicit() {
    let mut interrupted = summary(SOURCE, "session-interrupted", Some(WORKER), Some(TURN));
    set_outcome(
        &mut interrupted,
        OutcomeState::Interrupted,
        Some("operator_stop"),
        fact(
            SOURCE,
            "session-interrupted",
            Some(WORKER),
            Some(TURN),
            None,
            "interrupted",
            0,
            10,
        ),
    );
    let result = reduce_exception_candidates(&[interrupted], &[], true);
    assert_eq!(kinds(&result), vec![ExceptionKind::AgentInterrupted]);
    let candidate = &result.candidates[0];
    assert_eq!(
        candidate.detail,
        ExceptionDetail::Lifecycle {
            state: OutcomeState::Interrupted
        }
    );
    let SummaryValue::Known(code) = &candidate.recorded_reason else {
        panic!("recorded interrupted reason stays known");
    };
    assert_eq!(code.as_str(), "operator_stop");
    assert!(result.coverage.page_truncated);
    assert!(result.coverage.is_partial());
    assert!(
        result
            .coverage
            .reasons
            .contains(&ExceptionCoverageReason::InputPageTruncated)
    );

    let empty = reduce_exception_candidates(&[], &[], true);
    assert!(empty.candidates.is_empty());
    assert!(empty.coverage.page_truncated);
    assert!(
        empty
            .coverage
            .reasons
            .contains(&ExceptionCoverageReason::InputPageTruncated)
    );
    let complete = reduce_exception_candidates(&[], &[], false);
    assert!(complete.candidates.is_empty());
    assert!(complete.coverage.is_complete());
    assert!(!complete.coverage.is_exhausted());
}

#[test]
fn source_scope_capture_gap_keeps_session_absent() {
    let capture = capture_coverage(
        SOURCE,
        None,
        None,
        None,
        CaptureState::Unavailable,
        CoverageState::Unknown,
        Vec::new(),
        vec![CaptureReason::SourceUnavailable],
    );
    assert!(capture.is_valid());
    let result = reduce_exception_candidates(&[], &[capture], false);
    assert_eq!(
        kinds(&result),
        vec![ExceptionKind::IncompleteCaptureCoverage]
    );
    let candidate = &result.candidates[0];
    assert_eq!(candidate.scope.session_id, None);
    assert_eq!(candidate.scope.worker_id, None);
    assert_eq!(candidate.scope.turn_id, None);
    assert_eq!(candidate.scope.source_id.as_str(), SOURCE);
    assert_eq!(
        candidate.coverage,
        ExceptionCandidateCoverage::Capture {
            state: CaptureState::Unavailable,
            evidence_state: CoverageState::Unknown,
            page_truncated: false,
            collection_truncated: false,
            classes_truncated: false,
            classes: Vec::new(),
            reasons: vec![CaptureReason::SourceUnavailable],
        }
    );
}

#[test]
fn bounded_selection_preserves_running_priority_and_reports_exhaustion() {
    let mut summaries = Vec::new();
    for index in 0..40_u32 {
        let mut running = summary(
            SOURCE,
            &format!("session-running-{index}"),
            Some("worker-running"),
            Some("turn-running"),
        );
        set_outcome(
            &mut running,
            OutcomeState::Running,
            None,
            fact(
                SOURCE,
                &format!("session-running-{index}"),
                Some("worker-running"),
                Some("turn-running"),
                None,
                &format!("running-{index}"),
                0,
                100 + u64::from(index),
            ),
        );
        summaries.push(running);

        let mut request = summary(
            SOURCE,
            &format!("session-request-{index}"),
            Some("worker-request"),
            Some("turn-request"),
        );
        set_pending(
            &mut request,
            PendingRequestReason::UserInput,
            Some(NativeRequestKind::UserInput),
            Some(false),
            fact(
                SOURCE,
                &format!("session-request-{index}"),
                Some("worker-request"),
                Some("turn-request"),
                None,
                &format!("request-{index}"),
                0,
                100 - u64::from(index),
            ),
        );
        summaries.push(request);

        let mut completed = summary(
            SOURCE,
            &format!("session-done-{index}"),
            Some("worker-done"),
            Some("turn-done"),
        );
        set_outcome(
            &mut completed,
            OutcomeState::Completed,
            None,
            fact(
                SOURCE,
                &format!("session-done-{index}"),
                Some("worker-done"),
                Some("turn-done"),
                None,
                &format!("done-{index}"),
                0,
                90 + u64::from(index),
            ),
        );
        summaries.push(completed);
    }

    let result = reduce_exception_candidates(&summaries, &[], false);
    assert_eq!(result.candidates.len(), MAX_EXCEPTION_CANDIDATES);
    assert_eq!(result.coverage.candidates_considered, 120);
    assert_eq!(
        result.coverage.candidates_retained,
        MAX_EXCEPTION_CANDIDATES
    );
    assert!(result.coverage.candidates_truncated);
    assert!(result.coverage.is_exhausted());
    assert!(
        result
            .coverage
            .reasons
            .contains(&ExceptionCoverageReason::CandidateLimitReached)
    );
    assert!(
        result.candidates[..40]
            .iter()
            .all(|candidate| candidate.kind == ExceptionKind::AgentRunning)
    );
    assert!(
        result.candidates[40..]
            .iter()
            .all(|candidate| candidate.kind == ExceptionKind::PendingRequest)
    );
    // Running agents sort newest recorded first.
    assert_eq!(result.candidates[0].observed_at_unix_ns, Some(100 + 39));
    assert_eq!(result.candidates[39].observed_at_unix_ns, Some(100));
    // Requests sort oldest recorded first without a combined severity score.
    assert_eq!(result.candidates[40].observed_at_unix_ns, Some(61));
}

#[test]
fn evidence_is_bounded_and_truncation_is_explicit() {
    let mut summary = summary(SOURCE, SESSION, Some(WORKER), Some(TURN));
    set_outcome(
        &mut summary,
        OutcomeState::Completed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some(WORKER),
            Some(TURN),
            None,
            "done",
            0,
            100,
        ),
    );
    let mut checks = Vec::new();
    for index in 0..12_u32 {
        checks.push(check(
            &format!("check-{index}"),
            CheckResult::Passed,
            fact(
                SOURCE,
                SESSION,
                Some(WORKER),
                Some(TURN),
                None,
                &format!("check-fact-{index}"),
                0,
                10 + u64::from(index),
            ),
        ));
    }
    set_verification(&mut summary, VerificationStatus::Stale, checks, true);

    let result = reduce_exception_candidates(&[summary], &[], false);
    let candidate = &result.candidates[0];
    assert_eq!(candidate.evidence.len(), MAX_EXCEPTION_EVIDENCE_REFS);
    assert!(candidate.evidence_truncated);
    assert_eq!(
        candidate.detail,
        ExceptionDetail::Completed {
            verification: VerificationStatus::Stale,
            checks_truncated: true,
        }
    );
    assert_eq!(
        candidate.coverage,
        ExceptionCandidateCoverage::Summary {
            state: CoverageState::Partial,
            page_truncated: false,
            collection_truncated: true,
            reasons: vec![CoverageReason::CollectionLimitReached],
        }
    );
    assert_eq!(
        kinds(&result),
        vec![
            ExceptionKind::AgentCompletedWithStaleCheck,
            ExceptionKind::IncompleteSummaryCoverage,
        ]
    );
    assert_eq!(result.coverage.summary_coverage_incomplete, 1);
    assert!(result.coverage.evidence_truncated);
    assert!(!result.coverage.candidates_truncated);
    assert!(
        result
            .coverage
            .reasons
            .contains(&ExceptionCoverageReason::EvidenceLimitReached)
    );
    assert!(
        result
            .coverage
            .reasons
            .contains(&ExceptionCoverageReason::SummaryCoverageIncomplete)
    );
}

#[test]
fn capture_coverage_states_stay_distinct_from_agent_failure_and_zero() {
    let mut failed = summary(SOURCE, SESSION, Some(WORKER), Some(TURN));
    set_outcome(
        &mut failed,
        OutcomeState::Failed,
        None,
        fact(
            SOURCE,
            SESSION,
            Some(WORKER),
            Some(TURN),
            None,
            "agent-failed",
            0,
            10,
        ),
    );

    let incomplete = capture_coverage(
        SOURCE,
        Some(SESSION),
        Some(WORKER),
        Some(TURN),
        CaptureState::Partial,
        CoverageState::Partial,
        vec![
            class_coverage(
                CaptureClass::Checks,
                CaptureState::Captured,
                SummaryValue::Known(1),
                SummaryValue::Known(2),
                Vec::new(),
            ),
            class_coverage(
                CaptureClass::Commands,
                CaptureState::Unsupported,
                SummaryValue::NotApplicable,
                SummaryValue::NotApplicable,
                vec![CaptureReason::UnsupportedBySource],
            ),
            class_coverage(
                CaptureClass::ReportedEdits,
                CaptureState::MetadataOnly,
                SummaryValue::Unknown,
                SummaryValue::Unknown,
                vec![CaptureReason::MetadataOnly],
            ),
            class_coverage(
                CaptureClass::RevisionLinks,
                CaptureState::Unavailable,
                SummaryValue::Unknown,
                SummaryValue::Unknown,
                vec![CaptureReason::RevisionLinkageUnavailable],
            ),
        ],
        vec![CaptureReason::CollectorDelayed],
    );
    assert!(incomplete.is_valid());

    let complete = capture_coverage(
        SOURCE,
        Some("session-complete"),
        None,
        None,
        CaptureState::Captured,
        CoverageState::Complete,
        vec![class_coverage(
            CaptureClass::Checks,
            CaptureState::Captured,
            SummaryValue::Known(1),
            SummaryValue::Known(1),
            Vec::new(),
        )],
        Vec::new(),
    );
    assert!(complete.is_valid());

    let result = reduce_exception_candidates(&[failed], &[incomplete, complete], false);
    assert_eq!(
        kinds(&result),
        vec![
            ExceptionKind::AgentFailed,
            ExceptionKind::IncompleteCaptureCoverage
        ],
        "capture gaps stay in collection attention, separate from agent failure"
    );
    let collection = &result.candidates[1];
    assert_eq!(collection.category, ExceptionCategory::CollectionAttention);
    assert_eq!(collection.detail, ExceptionDetail::Collection);
    let ExceptionCandidateCoverage::Capture {
        state,
        evidence_state,
        page_truncated,
        collection_truncated,
        classes,
        reasons,
        ..
    } = &collection.coverage
    else {
        panic!("capture candidate carries capture coverage");
    };
    assert_eq!(*state, CaptureState::Partial);
    assert_eq!(*evidence_state, CoverageState::Partial);
    assert!(*page_truncated);
    assert!(*collection_truncated);
    assert_eq!(*reasons, vec![CaptureReason::CollectorDelayed]);
    assert_eq!(collection.scope.session_id.as_deref(), Some(SESSION));
    let unsupported = classes
        .iter()
        .find(|class| class.class == CaptureClass::Commands)
        .expect("unsupported class retained");
    assert_eq!(unsupported.state, CaptureState::Unsupported);
    assert_eq!(unsupported.observed, SummaryValue::NotApplicable);
    assert_eq!(unsupported.expected, SummaryValue::NotApplicable);
    assert!(!matches!(unsupported.observed, SummaryValue::Known(0)));
    assert_eq!(
        classes
            .iter()
            .find(|class| class.class == CaptureClass::ReportedEdits)
            .unwrap()
            .state,
        CaptureState::MetadataOnly
    );
    assert_eq!(
        classes
            .iter()
            .find(|class| class.class == CaptureClass::RevisionLinks)
            .unwrap()
            .state,
        CaptureState::Unavailable
    );
    assert_eq!(result.coverage.capture_coverage_incomplete, 1);
    assert_eq!(result.coverage.capture_scopes_examined, 2);
    assert!(
        !result
            .candidates
            .iter()
            .any(|candidate| candidate.scope.session_id.as_deref() == Some("session-complete"))
    );
}

#[test]
fn invalid_or_out_of_scope_inputs_are_ignored_and_reported() {
    let mut bad_fact = summary(SOURCE, SESSION, Some(WORKER), Some(TURN));
    set_pending(
        &mut bad_fact,
        PendingRequestReason::Recorded,
        None,
        None,
        fact(
            OTHER_SOURCE,
            SESSION,
            Some(WORKER),
            Some(TURN),
            None,
            "outside-scope",
            0,
            10,
        ),
    );
    let invalid_capture = capture_coverage(
        SOURCE,
        Some(SESSION),
        Some("bad worker"),
        None,
        CaptureState::Partial,
        CoverageState::Partial,
        Vec::new(),
        vec![CaptureReason::Unknown],
    );
    assert!(!invalid_capture.is_valid());

    let result = reduce_exception_candidates(&[bad_fact], &[invalid_capture], false);
    assert!(result.candidates.is_empty());
    assert!(result.coverage.invalid_inputs_ignored >= 2);
    assert!(result.coverage.is_partial());
    assert!(
        result
            .coverage
            .reasons
            .contains(&ExceptionCoverageReason::InvalidInputIgnored)
    );
}

#[test]
fn deduplicates_start_finish_and_companion_records_only_on_exact_operation_identity() {
    // Start and finish of one exact operation collapse into the finish
    // candidate with the start fact retained only as context.
    let mut start_summary = summary(SOURCE, SESSION, Some("worker-op"), Some(TURN));
    let start_fact = fact(
        SOURCE,
        SESSION,
        Some("worker-op"),
        Some(TURN),
        Some("op-1"),
        "tool-start",
        0,
        10,
    );
    set_action(
        &mut start_summary,
        WorkActionKind::Command,
        ActionResult::Started,
        "Command",
        start_fact.clone(),
    );
    let mut finish_summary = summary(SOURCE, SESSION, Some("worker-op"), Some(TURN));
    let finish_fact = fact(
        SOURCE,
        SESSION,
        Some("worker-op"),
        Some(TURN),
        Some("op-1"),
        "tool-finish",
        0,
        20,
    );
    set_action(
        &mut finish_summary,
        WorkActionKind::Command,
        ActionResult::Failed,
        "Command",
        finish_fact.clone(),
    );
    let start_finish = reduce_exception_candidates(&[start_summary, finish_summary], &[], false);
    assert_eq!(
        kinds(&start_finish),
        vec![ExceptionKind::RecordedToolFailed]
    );
    let tool = &start_finish.candidates[0];
    assert_eq!(tool.evidence[0].fact, finish_fact);
    assert_eq!(tool.evidence[0].kind, EvidenceReferenceKind::Failure);
    assert!(tool.evidence.iter().any(|reference| {
        reference.fact == start_fact
            && reference.kind == EvidenceReferenceKind::Outcome
            && reference.role == EvidenceReferenceRole::Context
    }));

    // A tool failure and a check failure on the same exact operation are
    // companions: one check candidate, with the tool fact as supporting
    // evidence. A different check category and a sibling worker stay separate.
    let mut companion = summary(SOURCE, SESSION, Some("worker-op"), Some(TURN));
    set_action(
        &mut companion,
        WorkActionKind::Mcp,
        ActionResult::Failed,
        "MCP call",
        fact(
            SOURCE,
            SESSION,
            Some("worker-op"),
            Some(TURN),
            Some("op-2"),
            "mcp-failed",
            0,
            30,
        ),
    );
    let check_fact = fact(
        SOURCE,
        SESSION,
        Some("worker-op"),
        Some(TURN),
        Some("op-2"),
        "check-test-failed",
        0,
        31,
    );
    let lint_fact = fact(
        SOURCE,
        SESSION,
        Some("worker-op"),
        Some(TURN),
        Some("op-2"),
        "check-lint-failed",
        0,
        32,
    );
    set_verification(
        &mut companion,
        VerificationStatus::Failed,
        vec![
            check("test", CheckResult::Failed, check_fact.clone()),
            check("lint", CheckResult::Failed, lint_fact.clone()),
        ],
        false,
    );

    let mut sibling = summary(SOURCE, SESSION, Some("worker-sibling"), Some(TURN));
    let sibling_fact = fact(
        SOURCE,
        SESSION,
        Some("worker-sibling"),
        Some(TURN),
        Some("op-2"),
        "check-sibling-failed",
        0,
        33,
    );
    set_verification(
        &mut sibling,
        VerificationStatus::Failed,
        vec![check("test", CheckResult::Failed, sibling_fact.clone())],
        false,
    );

    let result = reduce_exception_candidates(&[companion, sibling], &[], false);
    let check_failures: Vec<_> = result
        .candidates
        .iter()
        .filter(|candidate| candidate.kind == ExceptionKind::RecordedCheckFailed)
        .collect();
    assert_eq!(check_failures.len(), 3);
    assert!(
        result
            .candidates
            .iter()
            .all(|candidate| candidate.kind != ExceptionKind::RecordedToolFailed)
    );
    let worker_op_checks: Vec<_> = check_failures
        .iter()
        .filter(|candidate| candidate.scope.worker_id.as_deref() == Some("worker-op"))
        .collect();
    assert_eq!(worker_op_checks.len(), 2, "different checks are not merged");
    assert!(worker_op_checks.iter().any(|candidate| {
        candidate.evidence[0].fact == check_fact
            && candidate
                .evidence
                .iter()
                .any(|reference| reference.kind == EvidenceReferenceKind::Failure)
    }));
    assert!(
        worker_op_checks
            .iter()
            .any(|candidate| candidate.evidence[0].fact == lint_fact)
    );
    assert!(check_failures.iter().any(|candidate| {
        candidate.scope.worker_id.as_deref() == Some("worker-sibling")
            && candidate.evidence[0].fact == sibling_fact
    }));
}
