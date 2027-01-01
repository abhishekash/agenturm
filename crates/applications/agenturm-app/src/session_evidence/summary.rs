//! Provider-neutral work summary adapter for one recorded session page.
//!
//! This adapter only turns admitted observations and recorded session/task
//! metadata into the shared [`agenturm_kernel::work_summary`] contract. It
//! never consults provider-specific parsers, raw prompts, commands or private
//! notes and never derives task facts from model output.

#![allow(dead_code)] // Wired into later V2 UI and persistence work.

use std::collections::{BTreeMap, BTreeSet};

use agenturm_kernel::native_review::{NativeRequestKind, NativeRequestState};
use agenturm_kernel::operation_lifecycle::{OperationReduction, reduce_operations};
use agenturm_kernel::permission::PermissionDecisionKind;
use agenturm_kernel::turn_lifecycle::{
    TurnKey, TurnLifecycle, TurnTransitionKind, reduce_turn_lifecycles,
};
use agenturm_kernel::verification_outcome::{
    LatestCheckResult, OutcomeScopeKey, ScopedVerificationOutcome, VerificationOutcomeReduction,
    WaitResolutionKind, parse_check_result, reduce_verification_outcomes,
};
#[cfg(test)]
use agenturm_kernel::work_summary::MAX_WORK_SUMMARY_CHECKS;
use agenturm_kernel::work_summary::{
    ActionResult, ActionSummary, ChangeEvidence, CheckFact, CheckResult, CoverageReason,
    CoverageState, EvidenceCoverage, FactRef, MAX_WORK_SUMMARY_CHANGES, MAX_WORK_SUMMARY_FACTS,
    MAX_WORK_SUMMARY_LABEL_BYTES, MAX_WORK_SUMMARY_TEXT_BYTES, MAX_WORK_TASK_TITLE_BYTES,
    OutcomeState, OutcomeSummary, PendingRequestReason, PendingRequestSummary, RecordedLifecycle,
    RelationshipSummary, ReportedChangeFact, ReportedChangesSummary, SourceSessionKey,
    SourceSessionSummary, SummaryAnchor, SummaryTotal, SummaryValue, TaskOrigin, TurnWorkerKey,
    TurnWorkerSummary, UsageSummary, VerificationStatus, VerificationSummary,
    WORK_SUMMARY_CONTRACT_VERSION, WorkActionKind, WorkSummary, WorkSummaryScope, WorkTask,
    WorkTaskReference, recorded_time,
};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationKind, ObservationScope, is_lifecycle_state,
};
use agenturm_ui::{RecordedSession, RequestEntry};

/// Explicit operator-authored task metadata supplied to the adapter. The
/// private note and brief text of the stored task are intentionally absent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TaskContext {
    pub task_id: u64,
    pub revision: u64,
    pub title: Option<String>,
    pub completed: bool,
    pub archived: bool,
    pub updated_at_unix_ns: Option<u64>,
    pub anchor: Option<SummaryAnchor>,
}

/// Project one exact source/session page into the neutral summary contract.
pub(crate) fn project_session_summary(
    session: &RecordedSession,
    evidence: &[&Observation],
    task: Option<&TaskContext>,
    truncated: bool,
) -> WorkSummary {
    let source_id =
        ExtensionId::parse(session.harness_id.clone()).expect("recorded session source is valid");
    let snapshot_id = Some(session.snapshot_id);
    let rows = normalized_rows(session, evidence);
    let lifecycles = reduce_turn_lifecycles(&rows, snapshot_id, truncated);
    let operations = reduce_operations(&rows, snapshot_id);
    let mut verification_outcomes = reduce_verification_outcomes(&rows, snapshot_id, truncated);
    tighten_verification_ordering(&mut verification_outcomes, &rows);
    let selected_turn = selected_confirmed_turn(&lifecycles, session);
    let scoped_outcome =
        selected_outcome_scope(&verification_outcomes, session, selected_turn, &lifecycles);
    let scoped_changes =
        scoped_reported_changes(&operations.reported_changes, session, selected_turn);

    let task = task_summary(session, task);
    let source_session = source_session_summary(session);
    let turn_worker = turn_worker_summary(session, &rows, &lifecycles, truncated, snapshot_id);
    let latest_action = latest_action_summary(session, &rows, &lifecycles, snapshot_id);
    let pending_request = pending_request_summary(
        session,
        &source_id,
        &verification_outcomes,
        scoped_outcome,
        selected_turn,
        &lifecycles,
    );
    let (reported_changes, changes_truncated) =
        reported_changes_summary(&scoped_changes, truncated);
    let (verification, checks_truncated) = verification_summary(scoped_outcome, truncated);
    let outcome = outcome_summary(scoped_outcome);
    let usage = usage_summary(&rows, truncated);

    let mut summary = WorkSummary {
        contract_version: WORK_SUMMARY_CONTRACT_VERSION,
        scope: WorkSummaryScope {
            source_session: SourceSessionKey {
                source_id,
                session_id: session.session_id.clone(),
            },
            turn_worker: turn_worker_key(session.worker_id.as_deref(), session.turn_id.as_deref()),
            snapshot_id,
        },
        task,
        source_session,
        turn_worker,
        latest_action,
        pending_request,
        reported_changes,
        verification,
        outcome,
        usage,
        evidence_refs: Vec::new(),
        evidence_coverage: EvidenceCoverage {
            state: CoverageState::Unknown,
            page_truncated: truncated,
            collection_truncated: false,
            retained_observations: Some(session.review_version.retained_observations),
            receipt_sequence: Some(session.review_version.receipt_sequence),
            snapshot_id,
            reasons: Vec::new(),
        },
    };
    let operation_facts = scoped_operation_facts(&operations, session, selected_turn);
    let scoped_evidence = scoped_outcome.map_or(&[][..], |outcome| &outcome.evidence_refs[..]);
    let (evidence_refs, refs_truncated) =
        gather_evidence_refs(&summary, &scoped_changes, &operation_facts, scoped_evidence);
    let scope_truncated = scoped_outcome.is_some_and(|outcome| {
        outcome
            .coverage
            .has_reason(CoverageReason::CollectionLimitReached)
    });
    let collection_truncated =
        changes_truncated || checks_truncated || refs_truncated || scope_truncated;
    let mut reasons = Vec::new();
    if truncated {
        reasons.push(CoverageReason::EarlierObservationsOmitted);
    }
    if collection_truncated {
        reasons.push(CoverageReason::CollectionLimitReached);
    }
    if !session.pending_status_known {
        reasons.push(CoverageReason::PendingStatusUnknown);
    }
    let state = if truncated || collection_truncated || !session.pending_status_known {
        CoverageState::Partial
    } else {
        CoverageState::Complete
    };
    summary.evidence_refs = evidence_refs;
    summary.evidence_coverage = EvidenceCoverage {
        state,
        page_truncated: truncated,
        collection_truncated,
        retained_observations: Some(session.review_version.retained_observations),
        receipt_sequence: Some(session.review_version.receipt_sequence),
        snapshot_id,
        reasons,
    };
    summary
}

/// Reduce the exact session page through the shared lifecycle reducer,
/// preserving session source/session filtering and newest-revision handling.
pub(crate) fn project_session_turn_lifecycles(
    session: &RecordedSession,
    evidence: &[&Observation],
    truncated: bool,
) -> Vec<TurnLifecycle> {
    let rows = normalized_rows(session, evidence);
    reduce_turn_lifecycles(&rows, Some(session.snapshot_id), truncated)
}

/// Reduce the exact session page through the shared operation reducer,
/// preserving session source/session filtering and newest-revision handling.
/// This is a whole-session page projection: callers selecting one turn or
/// worker scope filter invocations and reported changes by exact key (the
/// summary adapter applies the session's pinned/selected scope before
/// projecting reported changes and evidence links).
pub(crate) fn project_session_operations(
    session: &RecordedSession,
    evidence: &[&Observation],
) -> OperationReduction {
    let rows = normalized_rows(session, evidence);
    reduce_operations(&rows, Some(session.snapshot_id))
}

fn normalized_rows<'a>(
    session: &RecordedSession,
    evidence: &[&'a Observation],
) -> Vec<&'a Observation> {
    let mut latest: BTreeMap<(&str, &str), &'a Observation> = BTreeMap::new();
    for &row in evidence {
        if row.harness_id.as_str() != session.harness_id
            || row.identity.scope != ObservationScope::Session
            || row.identity.session_id.as_deref() != Some(session.session_id.as_str())
        {
            continue;
        }
        let current = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }
    let mut rows: Vec<&'a Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|row| {
        (
            row.observed_at_unix_ns,
            row.harness_id.as_str(),
            row.event_id.as_str(),
            row.revision,
        )
    });
    rows
}

fn turn_worker_key(worker_id: Option<&str>, turn_id: Option<&str>) -> Option<TurnWorkerKey> {
    (worker_id.is_some() || turn_id.is_some()).then(|| TurnWorkerKey {
        worker_id: worker_id.map(str::to_owned),
        turn_id: turn_id.map(str::to_owned),
    })
}

fn task_summary(session: &RecordedSession, task: Option<&TaskContext>) -> SummaryValue<WorkTask> {
    if let Some(task) = task {
        return SummaryValue::Known(WorkTask {
            title: task
                .title
                .as_deref()
                .and_then(|title| bounded_text(title, MAX_WORK_TASK_TITLE_BYTES)),
            origin: TaskOrigin::OperatorTask,
            reference: Some(WorkTaskReference {
                task_id: task.task_id,
                revision: task.revision,
                updated_at_unix_ns: task.updated_at_unix_ns.and_then(recorded_time),
                anchor: task.anchor.clone(),
            }),
            completed: Some(task.completed),
            archived: Some(task.archived),
        });
    }
    match session
        .task_title
        .as_deref()
        .and_then(|title| bounded_text(title, MAX_WORK_TASK_TITLE_BYTES))
    {
        Some(title) => SummaryValue::Known(WorkTask {
            title: Some(title),
            origin: TaskOrigin::RecordedSessionTitle,
            reference: None,
            completed: None,
            archived: None,
        }),
        None => SummaryValue::Unknown,
    }
}

fn source_session_summary(session: &RecordedSession) -> SourceSessionSummary {
    let recorded_state = session
        .state
        .as_deref()
        .filter(|state| is_lifecycle_state(state))
        .map(|state| {
            SummaryValue::Known(RecordedLifecycle {
                state: state.to_owned(),
                reason_code: session.reason.as_deref().and_then(safe_reason_code),
            })
        })
        .unwrap_or(SummaryValue::Unknown);
    let relationship = match (&session.parent_session_id, session.relationship_kind) {
        (Some(parent), Some(kind))
            if !parent.is_empty()
                && parent.len() <= MAX_WORK_SUMMARY_TEXT_BYTES
                && !parent.chars().any(char::is_control) =>
        {
            SummaryValue::Known(RelationshipSummary {
                parent_session_id: parent.clone(),
                kind,
            })
        }
        (Some(_), Some(_)) => SummaryValue::Unknown,
        (None, None) => SummaryValue::Absent,
        _ => SummaryValue::Unknown,
    };
    SourceSessionSummary {
        recorded_state,
        relationship,
        updated_at_unix_ns: recorded_time(session.updated_at_unix_ns),
    }
}

fn turn_worker_summary(
    session: &RecordedSession,
    rows: &[&Observation],
    lifecycles: &[TurnLifecycle],
    truncated: bool,
    snapshot_id: Option<agenturm_kernel::ReadSnapshot>,
) -> SummaryValue<TurnWorkerSummary> {
    let selected_turn = selected_confirmed_turn(lifecycles, session);
    let in_scope = |row: &Observation| {
        operation_fact_in_scope(
            &FactRef::from_observation(row, snapshot_id),
            session,
            selected_turn,
        )
    };
    let turns: BTreeSet<(Option<&str>, &str)> = rows
        .iter()
        .filter_map(|row| {
            row.identity
                .turn_id
                .as_deref()
                .map(|turn| (row.identity.worker_id.as_deref(), turn))
        })
        .collect();
    let latest_lifecycle_row = rows.iter().rev().copied().find(|row| {
        in_scope(row)
            && matches!(
                &row.kind,
                ObservationKind::Lifecycle { state, .. } if is_lifecycle_state(state)
            )
    });
    let latest_turn_row = rows.iter().rev().copied().find(|row| {
        in_scope(row) && (row.identity.turn_id.is_some() || row.identity.worker_id.is_some())
    });
    if session.worker_id.is_none()
        && session.turn_id.is_none()
        && turns.is_empty()
        && latest_turn_row.is_none()
        && latest_lifecycle_row.is_none()
    {
        return SummaryValue::Unknown;
    }
    let mut turn_count = turns.len();
    if let Some(turn_id) = session.turn_id.as_deref()
        && !turns.iter().any(|(_, turn)| *turn == turn_id)
    {
        turn_count += 1;
    }
    let recorded_turns = if turn_count == 0 {
        SummaryValue::Unknown
    } else if truncated {
        SummaryValue::Partial(turn_count as u64)
    } else {
        SummaryValue::Known(turn_count as u64)
    };
    let state = if let Some(turn) = selected_turn {
        SummaryValue::Known(RecordedLifecycle {
            state: turn.outcome.recorded_state.clone(),
            reason_code: turn
                .outcome
                .reason_code
                .as_deref()
                .and_then(safe_reason_code),
        })
    } else if !lifecycles.is_empty() {
        // The selected turn scope is absent from this page; never borrow
        // another confirmed turn's state.
        SummaryValue::Unknown
    } else {
        latest_lifecycle_row
            .and_then(|row| match &row.kind {
                ObservationKind::Lifecycle { state, reason_code } if is_lifecycle_state(state) => {
                    Some(SummaryValue::Known(RecordedLifecycle {
                        state: state.clone(),
                        reason_code: reason_code.as_deref().and_then(safe_reason_code),
                    }))
                }
                _ => None,
            })
            .unwrap_or(SummaryValue::Unknown)
    };
    let latest_evidence = if let Some(turn) = selected_turn {
        rows.iter()
            .rev()
            .find(|row| TurnKey::from_observation(row).as_ref() == Some(&turn.key))
            .map(|row| SummaryValue::Known(FactRef::from_observation(row, snapshot_id)))
            .unwrap_or(SummaryValue::Unknown)
    } else if !lifecycles.is_empty() {
        SummaryValue::Unknown
    } else {
        latest_turn_row
            .or(latest_lifecycle_row)
            .map(|row| SummaryValue::Known(FactRef::from_observation(row, snapshot_id)))
            .unwrap_or(SummaryValue::Unknown)
    };
    let (worker_id, turn_id) = if let Some(turn) = selected_turn {
        (
            session
                .worker_id
                .clone()
                .or_else(|| turn.key.worker_id.clone()),
            session
                .turn_id
                .clone()
                .or_else(|| Some(turn.key.turn_id.clone())),
        )
    } else if !lifecycles.is_empty() {
        (session.worker_id.clone(), session.turn_id.clone())
    } else {
        (
            session
                .worker_id
                .clone()
                .or_else(|| latest_turn_row.and_then(|row| row.identity.worker_id.clone()))
                .or_else(|| latest_lifecycle_row.and_then(|row| row.identity.worker_id.clone())),
            session
                .turn_id
                .clone()
                .or_else(|| latest_turn_row.and_then(|row| row.identity.turn_id.clone()))
                .or_else(|| latest_lifecycle_row.and_then(|row| row.identity.turn_id.clone())),
        )
    };
    SummaryValue::Known(TurnWorkerSummary {
        worker_id,
        turn_id,
        recorded_turns,
        state,
        latest_evidence,
    })
}

fn latest_action_summary(
    session: &RecordedSession,
    rows: &[&Observation],
    lifecycles: &[TurnLifecycle],
    snapshot_id: Option<agenturm_kernel::ReadSnapshot>,
) -> SummaryValue<ActionSummary> {
    let selected_turn = selected_confirmed_turn(lifecycles, session);
    if selected_turn.is_none() && !lifecycles.is_empty() {
        // The selected turn scope is absent from this page; never borrow
        // another confirmed turn's action.
        return SummaryValue::Unknown;
    }
    let mut transition_by_event: BTreeMap<(&str, &str, u32), TurnTransitionKind> = BTreeMap::new();
    for turn in lifecycles {
        for transition in &turn.transitions {
            transition_by_event.insert(
                (
                    transition.fact.source_id.as_str(),
                    transition.fact.event_id.as_str(),
                    transition.fact.revision,
                ),
                transition.kind,
            );
        }
    }
    rows.iter()
        .rev()
        .filter(|row| {
            operation_fact_in_scope(
                &FactRef::from_observation(row, snapshot_id),
                session,
                selected_turn,
            )
        })
        .find_map(|row| {
            if let ObservationKind::Lifecycle { state, .. } = &row.kind
                && is_lifecycle_state(state)
                && state == "running"
            {
                let kind = *transition_by_event.get(&(
                    row.harness_id.as_str(),
                    row.event_id.as_str(),
                    row.revision,
                ))?;
                return match kind {
                    TurnTransitionKind::Started => action_summary(row, snapshot_id),
                    TurnTransitionKind::Resumed => Some(ActionSummary {
                        kind: WorkActionKind::Lifecycle,
                        result: ActionResult::Started,
                        label: "Turn resumed".into(),
                        fact: FactRef::from_observation(row, snapshot_id),
                    }),
                    _ => None,
                };
            }
            action_summary(row, snapshot_id)
        })
        .map(SummaryValue::Known)
        .unwrap_or(SummaryValue::Unknown)
}

/// Choose the selected confirmed turn. When `session.worker_id` is `None`, the
/// worker filter remains a wildcard for compatibility; if parallel workers
/// share the requested turn ID, selection is deterministic by latest recorded
/// signal and exact [`TurnKey`] tie-break. Callers scope evidence to this key.
fn selected_confirmed_turn<'a>(
    lifecycles: &'a [TurnLifecycle],
    session: &RecordedSession,
) -> Option<&'a TurnLifecycle> {
    lifecycles
        .iter()
        .filter(|turn| {
            session
                .turn_id
                .as_deref()
                .is_none_or(|turn_id| turn.key.turn_id == turn_id)
                && session
                    .worker_id
                    .as_deref()
                    .is_none_or(|worker_id| turn.key.worker_id.as_deref() == Some(worker_id))
        })
        .max_by(|left, right| {
            (left.last_observed_at_unix_ns, &left.key)
                .cmp(&(right.last_observed_at_unix_ns, &right.key))
        })
}

fn selected_outcome_scope<'a>(
    reduction: &'a VerificationOutcomeReduction,
    session: &RecordedSession,
    selected_turn: Option<&TurnLifecycle>,
    lifecycles: &[TurnLifecycle],
) -> Option<&'a ScopedVerificationOutcome> {
    if let Some(turn) = selected_turn {
        let key = OutcomeScopeKey::from_turn_key(&turn.key);
        return reduction.scope(&key);
    }
    if !lifecycles.is_empty() {
        // Never borrow another confirmed turn's verification or outcome for a
        // selected turn that is absent from this page.
        return None;
    }
    reduction
        .scopes
        .iter()
        .filter(|entry| scope_in_session(&entry.scope, session))
        .max_by(|left, right| {
            (left.last_observed_at_unix_ns, &left.scope)
                .cmp(&(right.last_observed_at_unix_ns, &right.scope))
        })
}

fn scope_in_session(scope: &OutcomeScopeKey, session: &RecordedSession) -> bool {
    scope.source_id.as_str() == session.harness_id
        && scope.session_id == session.session_id
        && session
            .turn_id
            .as_deref()
            .is_none_or(|turn| scope.turn_id.as_deref() == Some(turn))
        && session
            .worker_id
            .as_deref()
            .is_none_or(|worker| scope.worker_id.as_deref() == Some(worker))
}

fn outcome_summary(scoped: Option<&ScopedVerificationOutcome>) -> SummaryValue<OutcomeSummary> {
    match scoped.and_then(|entry| entry.outcome.as_ref()) {
        Some(outcome) => SummaryValue::Known(OutcomeSummary {
            state: outcome.state,
            reason_code: outcome.reason_code.as_deref().and_then(safe_reason_code),
            fact: outcome.fact.clone(),
        }),
        None => SummaryValue::Unknown,
    }
}

fn action_summary(
    row: &Observation,
    snapshot_id: Option<agenturm_kernel::ReadSnapshot>,
) -> Option<ActionSummary> {
    let (kind, result, label) = action_for(row)?;
    let label = bounded_text(label, MAX_WORK_SUMMARY_LABEL_BYTES)
        .unwrap_or_else(|| "Recorded action".into());
    Some(ActionSummary {
        kind,
        result,
        label,
        fact: FactRef::from_observation(row, snapshot_id),
    })
}

fn action_for(row: &Observation) -> Option<(WorkActionKind, ActionResult, &'static str)> {
    let mapped = match &row.kind {
        ObservationKind::SessionStarted => (
            WorkActionKind::Session,
            ActionResult::Recorded,
            "Session started",
        ),
        ObservationKind::SessionEnded => (
            WorkActionKind::Session,
            ActionResult::Recorded,
            "Session ended",
        ),
        ObservationKind::Activity { .. } => (
            WorkActionKind::Activity,
            ActionResult::Recorded,
            "Activity recorded",
        ),
        ObservationKind::Tool {
            category, result, ..
        } => {
            let (kind, label) = match category.as_str() {
                "shell" => (WorkActionKind::Command, "Command"),
                "file" => (WorkActionKind::FileOperation, "File operation"),
                "mcp" => (WorkActionKind::Mcp, "MCP call"),
                _ => (WorkActionKind::Tool, "Tool call"),
            };
            (kind, parse_result(result), label)
        }
        ObservationKind::FileEdit(_) => (
            WorkActionKind::FileEdit,
            ActionResult::Recorded,
            "File edit reported",
        ),
        ObservationKind::FileChange(_) => (
            WorkActionKind::FileChange,
            ActionResult::Recorded,
            "File change reported",
        ),
        ObservationKind::McpCall { result, .. } => {
            (WorkActionKind::Mcp, parse_result(result), "MCP call")
        }
        ObservationKind::NativeRequest(request) => {
            let (label, result) = match (request.request_kind, request.state) {
                (NativeRequestKind::Approval, NativeRequestState::Requested) => {
                    ("Approval requested", ActionResult::Started)
                }
                (NativeRequestKind::Approval, NativeRequestState::Closed) => {
                    ("Approval closed", ActionResult::Recorded)
                }
                (NativeRequestKind::UserInput, NativeRequestState::Requested) => {
                    ("User input requested", ActionResult::Started)
                }
                (NativeRequestKind::UserInput, NativeRequestState::Closed) => {
                    ("User input closed", ActionResult::Recorded)
                }
            };
            (WorkActionKind::Permission, result, label)
        }
        ObservationKind::PermissionDecision(decision) => {
            let result = if decision.decision == PermissionDecisionKind::Denied {
                ActionResult::Denied
            } else {
                ActionResult::Recorded
            };
            (WorkActionKind::Permission, result, "Permission decision")
        }
        ObservationKind::Lifecycle { state, .. } => match state.as_str() {
            "running" => (
                WorkActionKind::Lifecycle,
                ActionResult::Started,
                "Turn started",
            ),
            "completed" => (
                WorkActionKind::Lifecycle,
                ActionResult::Completed,
                "Turn completed",
            ),
            "failed" => (
                WorkActionKind::Lifecycle,
                ActionResult::Failed,
                "Turn failed",
            ),
            "interrupted" => (
                WorkActionKind::Lifecycle,
                ActionResult::Interrupted,
                "Turn interrupted",
            ),
            "paused" => (
                WorkActionKind::Lifecycle,
                ActionResult::Recorded,
                "Turn paused",
            ),
            _ => (
                WorkActionKind::Lifecycle,
                ActionResult::Unknown,
                "Lifecycle recorded",
            ),
        },
        ObservationKind::Check { category, result } => (
            WorkActionKind::Verification,
            match parse_check_result(result) {
                CheckResult::Passed => ActionResult::Passed,
                CheckResult::Failed => ActionResult::Failed,
                CheckResult::Unknown => ActionResult::Unknown,
            },
            check_label(category),
        ),
        ObservationKind::PullRequestRaised { .. } => (
            WorkActionKind::PullRequest,
            ActionResult::Recorded,
            "Pull request opened",
        ),
        ObservationKind::WorkerSpawn(_) => (
            WorkActionKind::Delegation,
            ActionResult::Recorded,
            "Child worker declared",
        ),
        ObservationKind::WorkerLaunch(_) => (
            WorkActionKind::Delegation,
            ActionResult::Recorded,
            "Child worker launched",
        ),
        ObservationKind::Message { role } if role == "user" => (
            WorkActionKind::UserRequest,
            ActionResult::Recorded,
            "User request recorded",
        ),
        ObservationKind::Message { .. } => return None,
        ObservationKind::Diagnostic { severity, .. } => (
            WorkActionKind::Diagnostic,
            match severity.as_str() {
                "error" => ActionResult::Failed,
                "warning" => ActionResult::Recorded,
                _ => ActionResult::Unknown,
            },
            "Diagnostic recorded",
        ),
        ObservationKind::Usage { .. }
        | ObservationKind::CreditUsage { .. }
        | ObservationKind::ReportedCost(_)
        | ObservationKind::SpanTokenUsage(_)
        | ObservationKind::MetricPoint(_)
        | ObservationKind::MetricDescriptor(_)
        | ObservationKind::HostSample(_)
        | ObservationKind::TraceSpan(_)
        | ObservationKind::TraceProgress(_)
        | ObservationKind::TraceSpanSummary(_)
        | ObservationKind::OtlpActivityLog(_)
        | ObservationKind::OtlpErrorLog(_)
        | ObservationKind::InternalReview(_)
        | ObservationKind::Relationship { .. }
        | ObservationKind::ArtifactRevision(_) => return None,
    };
    Some(mapped)
}

fn parse_result(raw: &str) -> ActionResult {
    match raw.to_ascii_lowercase().as_str() {
        "started" | "running" => ActionResult::Started,
        "passed" => ActionResult::Passed,
        "succeeded" | "success" | "ok" => ActionResult::Succeeded,
        "completed" => ActionResult::Completed,
        "failed" | "failure" | "error" => ActionResult::Failed,
        "interrupted" => ActionResult::Interrupted,
        "denied" => ActionResult::Denied,
        "recorded" => ActionResult::Recorded,
        _ => ActionResult::Unknown,
    }
}

fn check_label(category: &str) -> &'static str {
    match category {
        "test" => "Test check",
        "lint" => "Lint check",
        "build" => "Build check",
        _ => "Check",
    }
}

fn safe_check_category(category: &str) -> String {
    match category {
        "test" | "lint" | "build" => category.to_owned(),
        _ => "other".to_owned(),
    }
}

type WaitIdentity = (String, String, Option<String>, Option<String>, String);

struct PendingCandidate {
    kind: Option<NativeRequestKind>,
    reason: PendingRequestReason,
    seen: Option<bool>,
    fact: FactRef,
}

fn pending_request_summary(
    session: &RecordedSession,
    source_id: &ExtensionId,
    reduction: &VerificationOutcomeReduction,
    selected_outcome: Option<&ScopedVerificationOutcome>,
    selected_turn: Option<&TurnLifecycle>,
    lifecycles: &[TurnLifecycle],
) -> SummaryValue<PendingRequestSummary> {
    let mut candidates = Vec::new();
    let mut represented: BTreeSet<WaitIdentity> = BTreeSet::new();
    for entry in session
        .pending_requests
        .iter()
        .filter(|entry| request_entry_in_scope(entry, session, selected_turn, lifecycles))
    {
        if session_entry_resolved(entry, source_id, reduction) {
            continue;
        }
        represented.insert((
            entry.owner.source.clone(),
            entry.owner.session.clone(),
            entry.owner.worker.clone(),
            entry.owner.turn.clone(),
            entry.event_id.clone(),
        ));
        candidates.push(PendingCandidate {
            kind: entry.kind,
            reason: pending_reason_for(entry.kind),
            seen: Some(entry.seen),
            fact: FactRef {
                source_id: source_id.clone(),
                session_id: Some(entry.owner.session.clone()),
                worker_id: entry.owner.worker.clone(),
                turn_id: entry.owner.turn.clone(),
                operation_id: None,
                event_id: entry.event_id.clone(),
                revision: entry.revision,
                observed_at_unix_ns: recorded_time(entry.timestamp),
                snapshot_id: Some(session.snapshot_id),
            },
        });
    }
    if let Some(scoped) = selected_outcome {
        for wait in &scoped.pending_requests {
            if !wait.is_pending() {
                continue;
            }
            let key = (
                wait.owner.source_id.as_str().to_owned(),
                wait.owner.session_id.clone(),
                wait.owner.worker_id.clone(),
                wait.owner.turn_id.clone(),
                wait.fact.event_id.clone(),
            );
            if represented.contains(&key) {
                continue;
            }
            represented.insert(key);
            candidates.push(PendingCandidate {
                kind: Some(wait.kind),
                reason: wait.reason,
                seen: None,
                fact: wait.fact.clone(),
            });
        }
    }
    match candidates.into_iter().max_by(|left, right| {
        (
            left.fact.observed_at_unix_ns.unwrap_or(0),
            left.fact.event_id.as_str(),
            left.fact.revision,
        )
            .cmp(&(
                right.fact.observed_at_unix_ns.unwrap_or(0),
                right.fact.event_id.as_str(),
                right.fact.revision,
            ))
    }) {
        Some(candidate) => SummaryValue::Known(PendingRequestSummary {
            kind: candidate.kind,
            reason: candidate.reason,
            seen: candidate.seen,
            fact: candidate.fact,
        }),
        None if session.pending_status_known => SummaryValue::Absent,
        None => SummaryValue::Unknown,
    }
}

fn pending_reason_for(kind: Option<NativeRequestKind>) -> PendingRequestReason {
    match kind {
        Some(NativeRequestKind::Approval) => PendingRequestReason::Approval,
        Some(NativeRequestKind::UserInput) => PendingRequestReason::UserInput,
        None => PendingRequestReason::Recorded,
    }
}

fn request_entry_in_scope(
    request: &RequestEntry,
    session: &RecordedSession,
    selected_turn: Option<&TurnLifecycle>,
    lifecycles: &[TurnLifecycle],
) -> bool {
    if request.owner.source != session.harness_id || request.owner.session != session.session_id {
        return false;
    }
    if let Some(turn) = selected_turn {
        return request.owner.worker.as_deref() == turn.key.worker_id.as_deref()
            && request.owner.turn.as_deref() == Some(turn.key.turn_id.as_str());
    }
    if !lifecycles.is_empty() {
        return session
            .turn_id
            .as_deref()
            .is_some_and(|turn_id| request.owner.turn.as_deref() == Some(turn_id))
            && session
                .worker_id
                .as_deref()
                .is_none_or(|worker_id| request.owner.worker.as_deref() == Some(worker_id));
    }
    session
        .turn_id
        .as_deref()
        .is_none_or(|turn_id| request.owner.turn.as_deref() == Some(turn_id))
        && session
            .worker_id
            .as_deref()
            .is_none_or(|worker_id| request.owner.worker.as_deref() == Some(worker_id))
}

fn session_entry_resolved(
    entry: &RequestEntry,
    source_id: &ExtensionId,
    reduction: &VerificationOutcomeReduction,
) -> bool {
    let key = OutcomeScopeKey {
        source_id: source_id.clone(),
        session_id: entry.owner.session.clone(),
        worker_id: entry.owner.worker.clone(),
        turn_id: entry.owner.turn.clone(),
    };
    let Some(scope) = reduction.scope(&key) else {
        return false;
    };
    let end_after_entry = entry.timestamp != 0
        && scope.outcome.as_ref().is_some_and(|outcome| {
            matches!(
                outcome.state,
                OutcomeState::Completed | OutcomeState::Failed | OutcomeState::Interrupted
            ) && outcome
                .fact
                .observed_at_unix_ns
                .is_some_and(|at| at > entry.timestamp)
        });
    if end_after_entry {
        return true;
    }
    scope.pending_requests.iter().any(|wait| {
        if entry.kind.is_some_and(|kind| wait.kind != kind) {
            return false;
        }
        let Some(resolution) = &wait.resolution else {
            return false;
        };
        if !matches!(
            resolution.kind,
            WaitResolutionKind::PermissionDecision
                | WaitResolutionKind::RequestClosed
                | WaitResolutionKind::AuthoritativeTurnEnd
        ) {
            return false;
        }
        // A resolution clears only the exact request event it answered. Two
        // requests recorded at the same timestamp are distinct requests, so
        // time alone is never sufficient to clear a sibling wait.
        let same_fact = wait.fact.event_id == entry.event_id;
        let resolution_after_entry = resolution
            .fact
            .observed_at_unix_ns
            .is_none_or(|at| entry.timestamp == 0 || at >= entry.timestamp);
        same_fact && resolution_after_entry
    })
}

fn count_value(reported: bool, sum: u64, truncated: bool) -> SummaryValue<u64> {
    if !reported {
        SummaryValue::Unknown
    } else if truncated {
        SummaryValue::Partial(sum)
    } else {
        SummaryValue::Known(sum)
    }
}

fn reported_changes_summary(
    records: &[ReportedChangeFact],
    truncated: bool,
) -> (SummaryValue<ReportedChangesSummary>, bool) {
    let mut facts = records.to_vec();
    let mut edit_records = 0_u64;
    let (mut added, mut updated, mut deleted, mut moved) = (0_u64, 0_u64, 0_u64, 0_u64);
    let mut target_records = 0_u64;
    let mut reported_targets = 0_u64;
    for record in &facts {
        match record.evidence {
            ChangeEvidence::ReportedEdit => {
                edit_records += 1;
                added += record.added.known().copied().unwrap_or(0);
                updated += record.updated.known().copied().unwrap_or(0);
                deleted += record.deleted.known().copied().unwrap_or(0);
                moved += record.moved.known().copied().unwrap_or(0);
            }
            ChangeEvidence::ReportedTarget => {
                target_records += 1;
                reported_targets += record.files.known().copied().unwrap_or(0);
            }
            _ => {}
        }
    }
    if facts.is_empty() {
        return (
            if truncated {
                SummaryValue::Unknown
            } else {
                SummaryValue::Absent
            },
            false,
        );
    }
    let total_records = facts.len() as u64;
    let records_truncated = facts.len() > MAX_WORK_SUMMARY_CHANGES;
    let records = if records_truncated {
        facts.split_off(facts.len() - MAX_WORK_SUMMARY_CHANGES)
    } else {
        facts
    };
    let has_edits = edit_records != 0;
    let has_targets = target_records != 0;
    let summary = ReportedChangesSummary {
        records_total: if truncated {
            SummaryValue::Unknown
        } else {
            SummaryValue::Known(total_records)
        },
        added: count_value(has_edits, added, truncated),
        updated: count_value(has_edits, updated, truncated),
        deleted: count_value(has_edits, deleted, truncated),
        moved: count_value(has_edits, moved, truncated),
        reported_targets: if has_targets {
            count_value(true, reported_targets, truncated)
        } else {
            SummaryValue::NotApplicable
        },
        records,
        records_truncated,
    };
    let value = if truncated {
        SummaryValue::Partial(summary)
    } else {
        SummaryValue::Known(summary)
    };
    (value, records_truncated)
}

/// Tighten scoped check currency so a passing check must strictly precede
/// every later edit. The shared kernel reducer marks missing times as unknown,
/// but a non-zero tie still fails to prove that a pass followed an edit at the
/// same recorded instant; an equal timestamp cannot assert a current pass.
fn tighten_verification_ordering(
    reduction: &mut VerificationOutcomeReduction,
    rows: &[&Observation],
) {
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
            .filter(|at| *at > 0)
            .collect();
        for check in &mut scope.latest_checks {
            if check.result != CheckResult::Passed || check.ordering_unknown {
                continue;
            }
            let Some(check_row) = scoped_rows.iter().find(|row| {
                matches!(row.kind, ObservationKind::Check { .. })
                    && row.event_id == check.fact.event_id
                    && row.harness_id.as_str() == check.fact.source_id.as_str()
                    && row.revision == check.fact.revision
            }) else {
                continue;
            };
            if check_row.observed_at_unix_ns != 0
                && edit_times.contains(&check_row.observed_at_unix_ns)
            {
                check.ordering_unknown = true;
            }
        }
        scope.verification_status = verification_status_for(&scope.latest_checks);
    }
}

fn verification_status_for(checks: &[LatestCheckResult]) -> VerificationStatus {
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

fn verification_summary(
    scoped: Option<&ScopedVerificationOutcome>,
    truncated: bool,
) -> (SummaryValue<VerificationSummary>, bool) {
    let Some(scoped) = scoped else {
        return (SummaryValue::Unknown, false);
    };
    if scoped.checks.is_empty() {
        return (SummaryValue::Unknown, false);
    }
    let checks = scoped
        .checks
        .iter()
        .map(|check| CheckFact {
            category: safe_check_category(&check.category),
            result: check.result,
            fact: check.fact.clone(),
        })
        .collect();
    let summary = VerificationSummary {
        status: scoped.verification_status,
        checks_total: scoped.checks_total.clone(),
        failed_checks: scoped.failed_checks.clone(),
        checks,
        checks_truncated: scoped.checks_truncated,
    };
    let value = if truncated {
        SummaryValue::Partial(summary)
    } else {
        SummaryValue::Known(summary)
    };
    (value, scoped.checks_truncated)
}

fn usage_summary(rows: &[&Observation], truncated: bool) -> SummaryValue<UsageSummary> {
    let mut token_records = 0_u64;
    let mut sums = [0_u128; 5];
    let mut reported = [0_u64; 5];
    let mut add = |values: [Option<u64>; 5]| {
        for (index, value) in values.into_iter().enumerate() {
            if let Some(value) = value {
                sums[index] += u128::from(value);
                reported[index] += 1;
            }
        }
    };
    let mut credits = 0_u128;
    let mut credit_records = 0_u64;
    let mut cost_records = 0_u64;
    for row in rows {
        match &row.kind {
            ObservationKind::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                total_tokens,
            } => {
                token_records += 1;
                add([
                    *input_tokens,
                    *output_tokens,
                    *cache_read_tokens,
                    *cache_write_tokens,
                    *total_tokens,
                ]);
            }
            ObservationKind::SpanTokenUsage(usage) => {
                token_records += 1;
                add([
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cache_read_input_tokens,
                    usage.cache_write_input_tokens,
                    usage.total_tokens,
                ]);
            }
            ObservationKind::CreditUsage { nanocredits } => {
                credit_records += 1;
                credits = credits.saturating_add(u128::from(*nanocredits));
            }
            ObservationKind::ReportedCost(_) => cost_records += 1,
            _ => {}
        }
    }
    if token_records == 0 && credit_records == 0 && cost_records == 0 {
        return SummaryValue::Unknown;
    }
    let total_of = |index: usize| SummaryTotal {
        value: if reported[index] == 0 {
            SummaryValue::Unknown
        } else if truncated || reported[index] < token_records {
            SummaryValue::Partial(sum_u64(sums[index]))
        } else {
            SummaryValue::Known(sum_u64(sums[index]))
        },
        reported: reported[index],
        total: token_records,
    };
    let summary = UsageSummary {
        token_records,
        input_tokens: total_of(0),
        output_tokens: total_of(1),
        cache_read_tokens: total_of(2),
        cache_write_tokens: total_of(3),
        total_tokens: total_of(4),
        credits_nanocredits: if credit_records == 0 {
            SummaryValue::Unknown
        } else if truncated {
            SummaryValue::Partial(sum_u64(credits))
        } else {
            SummaryValue::Known(sum_u64(credits))
        },
        cost_records: if cost_records == 0 {
            SummaryValue::Unknown
        } else if truncated {
            SummaryValue::Partial(cost_records)
        } else {
            SummaryValue::Known(cost_records)
        },
    };
    if truncated {
        SummaryValue::Partial(summary)
    } else {
        SummaryValue::Known(summary)
    }
}

fn sum_u64(value: u128) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn operation_fact_in_scope(
    fact: &FactRef,
    session: &RecordedSession,
    selected_turn: Option<&TurnLifecycle>,
) -> bool {
    if fact.source_id.as_str() != session.harness_id
        || fact.session_id.as_deref() != Some(session.session_id.as_str())
    {
        return false;
    }
    if let Some(turn) = selected_turn {
        return fact.worker_id == turn.key.worker_id
            && fact.turn_id.as_deref() == Some(turn.key.turn_id.as_str());
    }
    if let Some(turn_id) = session.turn_id.as_deref()
        && fact.turn_id.as_deref() != Some(turn_id)
    {
        return false;
    }
    if let Some(worker_id) = session.worker_id.as_deref()
        && fact.worker_id.as_deref() != Some(worker_id)
    {
        return false;
    }
    true
}

fn scoped_reported_changes(
    records: &[ReportedChangeFact],
    session: &RecordedSession,
    selected_turn: Option<&TurnLifecycle>,
) -> Vec<ReportedChangeFact> {
    records
        .iter()
        .filter(|record| operation_fact_in_scope(&record.fact, session, selected_turn))
        .cloned()
        .collect()
}

fn scoped_operation_facts(
    reduction: &OperationReduction,
    session: &RecordedSession,
    selected_turn: Option<&TurnLifecycle>,
) -> Vec<FactRef> {
    let mut facts = Vec::new();
    for invocation in &reduction.invocations {
        for fact in &invocation.facts {
            if operation_fact_in_scope(fact, session, selected_turn) {
                facts.push(fact.clone());
            }
        }
    }
    for unbound in &reduction.unbound_results {
        if operation_fact_in_scope(&unbound.fact, session, selected_turn) {
            facts.push(unbound.fact.clone());
        }
    }
    facts
}

fn gather_evidence_refs(
    summary: &WorkSummary,
    reported_changes: &[ReportedChangeFact],
    operation_facts: &[FactRef],
    scoped_evidence: &[FactRef],
) -> (Vec<FactRef>, bool) {
    let mut refs = Vec::new();
    let mut truncated = false;
    let mut push = |fact: &FactRef| {
        if refs.iter().any(|existing| existing == fact) {
            return;
        }
        if refs.len() == MAX_WORK_SUMMARY_FACTS {
            truncated = true;
            return;
        }
        refs.push(fact.clone());
    };
    if let Some(action) = summary.latest_action.known() {
        push(&action.fact);
    }
    if let Some(request) = summary.pending_request.known() {
        push(&request.fact);
    }
    if let Some(turn_worker) = summary.turn_worker.known()
        && let Some(fact) = turn_worker.latest_evidence.known()
    {
        push(fact);
    }
    for change in reported_changes {
        push(&change.fact);
    }
    if let Some(verification) = summary.verification.known() {
        for check in &verification.checks {
            push(&check.fact);
        }
    }
    if let Some(outcome) = summary.outcome.known() {
        push(&outcome.fact);
    }
    for fact in scoped_evidence {
        push(fact);
    }
    for fact in operation_facts {
        push(fact);
    }
    (refs, truncated)
}

fn bounded_text(value: &str, max_bytes: usize) -> Option<String> {
    let filtered: String = value
        .chars()
        .filter(|ch| !ch.is_control() && !is_bidi(*ch))
        .collect();
    let text = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    if text.len() <= max_bytes {
        return Some(text);
    }
    if max_bytes == 0 {
        return None;
    }
    let ellipsis = "...";
    let limit = max_bytes.saturating_sub(ellipsis.len());
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        let next = index + ch.len_utf8();
        if next > limit {
            break;
        }
        end = next;
    }
    (end != 0).then(|| format!("{}{}", &text[..end], ellipsis))
}

fn is_bidi(ch: char) -> bool {
    matches!(
        ch,
        '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

fn safe_reason_code(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
        }))
    .then(|| value.to_owned())
}

pub(crate) mod priority;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod v2_e02_tests;

#[cfg(test)]
mod v2_e03_tests;

#[cfg(test)]
mod v2_e04_tests;
