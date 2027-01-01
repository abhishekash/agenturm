//! Ranked session concerns derived only from admitted, typed work-summary facts.
//!
//! Ranking never infers attention from silence: a pending request exists only
//! when one was recorded and not resolved; a failure only from a recorded
//! failed/interrupted outcome or failed check; an active operation only from a
//! recorded started operation in a non-terminal scope. A quiet running run
//! carries only its quiet outcome, never an inferred pending request, failure
//! or active operation.

use agenturm_kernel::native_review::NativeRequestKind;
use agenturm_kernel::work_summary::{
    ActionResult, CheckResult, FactRef, OutcomeState, SummaryValue, VerificationStatus,
    VerificationSummary, WorkActionKind, WorkSummary,
};

/// Ordered attention classes. Lower ranks are more actionable.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum PriorityKind {
    PendingInput,
    OpenFailure,
    ActiveOperation,
    StaleCheck,
    Outcome,
}

impl PriorityKind {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::PendingInput => "Needs action",
            Self::OpenFailure => "Failure",
            Self::ActiveOperation => "Active",
            Self::StaleCheck => "Stale checks",
            Self::Outcome => "Outcome",
        }
    }

    /// Whether this class asks the operator to intervene or investigate.
    pub(crate) const fn needs_attention(self) -> bool {
        !matches!(self, Self::Outcome)
    }
}

/// One ranked, plain-language fact with a single evidence reference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PriorityLead {
    pub kind: PriorityKind,
    /// Short operator-facing head line (no raw identifiers or reason codes).
    pub headline: String,
    /// Consequence or uncertainty that changes the next decision.
    pub impact: Option<String>,
    /// The exact admitted fact supporting the lead, when one exists.
    pub fact: Option<FactRef>,
    /// A quiet recorded outcome (for example a running run with no action).
    pub quiet: bool,
}

impl PriorityLead {
    pub(crate) fn row_value(&self) -> String {
        match &self.impact {
            Some(impact) => format!("{} · {impact}", self.headline),
            None => self.headline.clone(),
        }
    }
}

/// All recorded leads in stable priority order. Empty when no typed fact
/// establishes a concern or outcome (unknown stays unknown).
pub(crate) fn rank(summary: &WorkSummary) -> Vec<PriorityLead> {
    let mut leads = Vec::new();
    if let Some(pending) = pending_lead(summary) {
        leads.push(pending);
    }
    if let Some(failure) = failure_lead(summary) {
        leads.push(failure);
    }
    if let Some(active) = active_operation_lead(summary) {
        leads.push(active);
    }
    if let Some(stale) = stale_check_lead(summary) {
        leads.push(stale);
    }
    if let Some(outcome) = outcome_lead(summary) {
        // A failed or stale check already decides the next step; echoing a
        // green completion beside it would compete with the actionable fact.
        let superseded = leads.iter().any(|lead| {
            matches!(
                lead.kind,
                PriorityKind::OpenFailure | PriorityKind::StaleCheck
            )
        });
        // A quiet running outcome adds no information while a stronger lead
        // (pending input or an active operation) is already present.
        let quiet_redundant = outcome.quiet && !leads.is_empty();
        if !superseded && !quiet_redundant {
            leads.push(outcome);
        }
    }
    leads.sort_by_key(|lead| lead.kind);
    leads
}

/// The single strongest recorded lead, if any.
pub(crate) fn highest(summary: &WorkSummary) -> Option<PriorityLead> {
    rank(summary).into_iter().next()
}

/// Whether any recorded lead asks for attention or investigation. A quiet
/// running/completed outcome alone is not attention.
pub(crate) fn needs_attention(summary: &WorkSummary) -> bool {
    rank(summary)
        .iter()
        .any(|lead| lead.kind.needs_attention() && !lead.quiet)
}

fn pending_lead(summary: &WorkSummary) -> Option<PriorityLead> {
    let pending = match &summary.pending_request {
        SummaryValue::Known(pending) | SummaryValue::Partial(pending) => pending,
        _ => return None,
    };
    let headline = match pending.kind {
        Some(NativeRequestKind::Approval) => "Approval requested",
        Some(NativeRequestKind::UserInput) => "Input requested",
        None => "Request recorded",
    };
    let mut headline = headline.to_owned();
    if pending.seen == Some(false) {
        headline.push_str(" · unseen");
    }
    let impact = match pending.reason {
        agenturm_kernel::work_summary::PendingRequestReason::Approval => {
            Some("waiting for your decision".into())
        }
        agenturm_kernel::work_summary::PendingRequestReason::UserInput => {
            Some("waiting for your answer".into())
        }
        agenturm_kernel::work_summary::PendingRequestReason::Recorded => {
            Some("response needed".into())
        }
    };
    Some(PriorityLead {
        kind: PriorityKind::PendingInput,
        headline,
        impact,
        fact: Some(pending.fact.clone()),
        quiet: false,
    })
}

fn failure_lead(summary: &WorkSummary) -> Option<PriorityLead> {
    let outcome = summary.outcome.known();
    let outcome_failure = outcome.filter(|outcome| {
        matches!(
            outcome.state,
            OutcomeState::Failed | OutcomeState::Interrupted
        )
    });
    let failed_verification = summary
        .verification
        .known()
        .filter(|verification| verification.status == VerificationStatus::Failed);
    if outcome_failure.is_none() && failed_verification.is_none() {
        return None;
    }
    let mut headline = String::new();
    let mut fact = None;
    if let Some(outcome) = outcome_failure {
        headline.push_str(match outcome.state {
            OutcomeState::Failed => "Agent turn failed",
            OutcomeState::Interrupted => "Agent turn interrupted",
            _ => unreachable!(),
        });
        fact = Some(outcome.fact.clone());
    }
    if let Some(verification) = failed_verification {
        let failed = failed_categories(verification, |result| result == CheckResult::Failed);
        let check = if failed.is_empty() {
            "Check failed".to_owned()
        } else {
            format!("check failed · {}", failed.join(", "))
        };
        if headline.is_empty() {
            headline = check;
        } else {
            headline.push_str(&format!(" · {check}"));
        }
        if fact.is_none() {
            fact = verification
                .checks
                .iter()
                .rev()
                .find(|check| check.result == CheckResult::Failed)
                .map(|check| check.fact.clone());
        }
    }
    Some(PriorityLead {
        kind: PriorityKind::OpenFailure,
        headline,
        impact: Some("the recorded run is not clean".into()),
        fact,
        quiet: false,
    })
}

fn active_operation_lead(summary: &WorkSummary) -> Option<PriorityLead> {
    let action = summary.latest_action.known()?;
    if action.result != ActionResult::Started {
        return None;
    }
    // Lifecycle starts and requests describe the run, not a tool operation.
    if matches!(
        action.kind,
        WorkActionKind::Lifecycle | WorkActionKind::Session | WorkActionKind::UserRequest
    ) {
        return None;
    }
    if let Some(outcome) = summary.outcome.known()
        && matches!(
            outcome.state,
            OutcomeState::Completed | OutcomeState::Failed | OutcomeState::Interrupted
        )
    {
        return None;
    }
    let impact = match summary.outcome.known().map(|outcome| outcome.state) {
        Some(OutcomeState::Running) => Some("run is active".into()),
        Some(OutcomeState::Paused) => Some("run is paused".into()),
        _ => Some("no result recorded in this scope".into()),
    };
    Some(PriorityLead {
        kind: PriorityKind::ActiveOperation,
        headline: format!("{} started", action.label),
        impact,
        fact: Some(action.fact.clone()),
        quiet: false,
    })
}

fn stale_check_lead(summary: &WorkSummary) -> Option<PriorityLead> {
    let verification = summary
        .verification
        .known()
        .filter(|verification| verification.status == VerificationStatus::Stale)?;
    let passed = failed_categories(verification, |result| result == CheckResult::Passed);
    let headline = if passed.is_empty() {
        "Checks stale".to_owned()
    } else {
        format!("Checks stale · {}", passed.join(", "))
    };
    let fact = verification
        .checks
        .iter()
        .rev()
        .find(|check| check.result == CheckResult::Passed)
        .or_else(|| verification.checks.last())
        .map(|check| check.fact.clone());
    Some(PriorityLead {
        kind: PriorityKind::StaleCheck,
        headline,
        impact: Some("a later edit is not covered by the recorded pass".into()),
        fact,
        quiet: false,
    })
}

fn outcome_lead(summary: &WorkSummary) -> Option<PriorityLead> {
    let outcome = summary.outcome.known()?;
    // A failed/interrupted outcome already leads as an open failure; echoing it
    // as an outcome row duplicates the same fact.
    if matches!(
        outcome.state,
        OutcomeState::Failed | OutcomeState::Interrupted
    ) {
        return None;
    }
    let (headline, quiet) = match outcome.state {
        OutcomeState::Completed => ("Agent completed", false),
        OutcomeState::Running => ("Agent running", true),
        OutcomeState::Paused => ("Agent paused", true),
        OutcomeState::Unknown => ("Agent outcome unknown", true),
        OutcomeState::Failed | OutcomeState::Interrupted => unreachable!(),
    };
    let verification = summary.verification.known();
    let impact = match verification.map(|verification| verification.status) {
        Some(VerificationStatus::Passed) => {
            let passed = failed_categories(verification.unwrap(), |result| {
                result == CheckResult::Passed
            });
            Some(if passed.is_empty() {
                "recorded checks passed".to_owned()
            } else {
                format!("recorded checks passed · {}", passed.join(", "))
            })
        }
        Some(VerificationStatus::Failed | VerificationStatus::Stale) => None,
        Some(VerificationStatus::Unknown) => {
            Some("check result or ordering not established".into())
        }
        None => Some("no current check recorded in this scope".into()),
    };
    Some(PriorityLead {
        kind: PriorityKind::Outcome,
        headline: headline.into(),
        impact,
        fact: Some(outcome.fact.clone()),
        quiet,
    })
}

fn failed_categories(
    verification: &VerificationSummary,
    matches_result: impl Fn(CheckResult) -> bool,
) -> Vec<String> {
    let mut latest: std::collections::BTreeMap<&str, CheckResult> =
        std::collections::BTreeMap::new();
    for check in &verification.checks {
        latest.insert(check.category.as_str(), check.result);
    }
    latest
        .into_iter()
        .filter(|(_, result)| matches_result(*result))
        .map(|(category, _)| category.to_owned())
        .collect()
}

/// Render the lead as an operator-facing Overview row. Returns `None` when no
/// typed fact establishes an outcome or concern.
pub(crate) fn overview_row(summary: &WorkSummary) -> Option<(String, String)> {
    highest(summary).map(|lead| (lead.kind.label().to_owned(), lead.row_value()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_evidence::summary::project_session_summary;
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ReadSnapshot,
    };
    use agenturm_ui::{
        HomeEvidence, RecordedSession, RequestEntry, RequestProof, ReviewVersion, WorkAnchor,
    };

    const SOURCE: &str = "harness.priority-synthetic";
    const SESSION: &str = "priority-session";
    const WORKER: &str = "priority-worker";
    const TURN: &str = "priority-turn";

    fn session() -> RecordedSession {
        RecordedSession {
            harness_id: SOURCE.into(),
            provider_display_name: None,
            session_id: SESSION.into(),
            worker_id: Some(WORKER.into()),
            task_title: Some("Priority test".into()),
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 100,
            snapshot_id: ReadSnapshot::from(1),
            state: None,
            reason: None,
            turn_id: Some(TURN.into()),
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: ReviewVersion {
                receipt_sequence: 1,
                retained_observations: 1,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        }
    }

    fn observation(event_id: &str, at: u64, kind: ObservationKind) -> Observation {
        let mut identity = ObservationIdentity::session(SESSION);
        identity.worker_id = Some(WORKER.into());
        identity.turn_id = Some(TURN.into());
        Observation {
            harness_id: ExtensionId::parse(SOURCE).unwrap(),
            event_id: event_id.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind,
        }
    }

    fn request_entry(event_id: &str, at: u64) -> RequestEntry {
        RequestEntry {
            owner: WorkAnchor {
                source: SOURCE.into(),
                session: SESSION.into(),
                worker: Some(WORKER.into()),
                turn: Some(TURN.into()),
            },
            event_id: event_id.into(),
            revision: 0,
            timestamp: at,
            reason: "recorded".into(),
            kind: Some(NativeRequestKind::Approval),
            command: None,
            seen: false,
            proof: RequestProof {
                snapshot_id: ReadSnapshot::from(1),
                history_identity: None,
            },
        }
    }

    fn summarize(session: &RecordedSession, rows: &[Observation], truncated: bool) -> WorkSummary {
        let refs: Vec<&Observation> = rows.iter().collect();
        project_session_summary(session, &refs, None, truncated)
    }

    fn requested(
        event_id: &str,
        at: u64,
        request_id: &str,
        kind: NativeRequestKind,
    ) -> Observation {
        observation(
            event_id,
            at,
            ObservationKind::NativeRequest(agenturm_kernel::native_review::NativeRequest {
                request_id: request_id.into(),
                request_kind: kind,
                state: agenturm_kernel::native_review::NativeRequestState::Requested,
            }),
        )
    }

    fn decision(request_id: &str, at: u64) -> Observation {
        observation(
            "wait-answer",
            at,
            ObservationKind::PermissionDecision(agenturm_kernel::permission::PermissionDecision {
                request_id: Some(request_id.into()),
                decision: agenturm_kernel::permission::PermissionDecisionKind::Allowed,
                capability: "shell".into(),
                target: "synthetic command".into(),
                scope: agenturm_kernel::permission::PermissionScope::Once,
                origin: agenturm_kernel::permission::PermissionOrigin::User,
            }),
        )
    }

    #[test]
    fn priority_rank_orders_pending_failure_active_stale_outcome() {
        let mut session = session();
        session.pending_requests.push(request_entry("wait", 5));
        let rows = vec![
            requested("wait", 5, "wait-id", NativeRequestKind::Approval),
            observation(
                "check-fail",
                10,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "failed".into(),
                },
            ),
            observation(
                "shell-started",
                20,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "started".into(),
                    operation: None,
                },
            ),
        ];
        let summary = summarize(&session, &rows, false);
        let kinds: Vec<PriorityKind> = rank(&summary).into_iter().map(|lead| lead.kind).collect();
        assert_eq!(
            kinds,
            vec![
                PriorityKind::PendingInput,
                PriorityKind::OpenFailure,
                PriorityKind::ActiveOperation
            ]
        );
        let highest = highest(&summary).expect("pending input leads");
        assert_eq!(highest.kind, PriorityKind::PendingInput);
        assert_eq!(highest.headline, "Approval requested · unseen");
        assert!(
            overview_row(&summary)
                .unwrap()
                .1
                .contains("Approval requested"),
            "overview row leads with pending input"
        );
        assert!(needs_attention(&summary));

        // Pending resolves -> the open failure becomes the strongest concern.
        let resolved_rows = {
            let mut rows = rows.clone();
            rows.push(decision("wait-id", 30));
            rows
        };
        let resolved = summarize(&session, &resolved_rows, false);
        assert_eq!(
            rank(&resolved)[0].kind,
            PriorityKind::OpenFailure,
            "resolution clears the wait, leaving the next ranked concern"
        );

        // Stale check outranks a green completed outcome.
        let stale_rows = vec![
            observation(
                "check-pass",
                10,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            observation(
                "later-edit",
                20,
                ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                    updated: 1,
                    ..Default::default()
                }),
            ),
            observation(
                "turn-end",
                30,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ];
        let stale = summarize(&session, &stale_rows, false);
        let ranked = rank(&stale);
        assert_eq!(ranked[0].kind, PriorityKind::StaleCheck);
        assert!(
            ranked[0].headline.contains("Checks stale"),
            "{:?}",
            ranked[0]
        );
        assert!(ranked.iter().all(|lead| lead.headline != "Agent completed"));
    }

    #[test]
    fn priority_quiet_running_agent_stays_quiet() {
        let current = session();
        let rows = vec![
            observation(
                "started",
                10,
                ObservationKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            ),
            observation(
                "user-request",
                11,
                ObservationKind::Message {
                    role: "user".into(),
                },
            ),
        ];
        let summary = summarize(&current, &rows, false);
        let leads = rank(&summary);
        assert_eq!(leads.len(), 1, "{leads:?}");
        assert_eq!(leads[0].kind, PriorityKind::Outcome);
        assert_eq!(leads[0].headline, "Agent running");
        assert!(leads[0].quiet);
        assert!(
            leads[0]
                .impact
                .as_deref()
                .is_some_and(|impact| impact.contains("no current check recorded")),
            "{:?}",
            leads[0]
        );
        assert!(!needs_attention(&summary), "running alone is not attention");
        // No silence-based conclusions: no pending/failure/active leads.
        assert!(leads.iter().all(|lead| !lead.kind.needs_attention()));

        // Empty evidence stays unknown rather than inventing idle/completed.
        let empty = summarize(&current, &[], false);
        assert!(rank(&empty).is_empty());
        assert!(!needs_attention(&empty));
    }

    #[test]
    fn priority_later_resolution_clears_only_its_matching_request() {
        let mut session = session();
        let mut first = request_entry("request-a", 10);
        first.kind = Some(NativeRequestKind::Approval);
        let mut second = request_entry("request-b", 10);
        second.kind = Some(NativeRequestKind::UserInput);
        session.pending_requests = vec![first, second];
        // Two stored requests share the same recorded timestamp. Resolving the
        // exact later event must clear only that request, never its sibling.
        let rows = vec![
            observation(
                "request-a",
                10,
                ObservationKind::NativeRequest(agenturm_kernel::native_review::NativeRequest {
                    request_id: "id-a".into(),
                    request_kind: NativeRequestKind::Approval,
                    state: agenturm_kernel::native_review::NativeRequestState::Requested,
                }),
            ),
            observation(
                "request-b",
                10,
                ObservationKind::NativeRequest(agenturm_kernel::native_review::NativeRequest {
                    request_id: "id-b".into(),
                    request_kind: NativeRequestKind::UserInput,
                    state: agenturm_kernel::native_review::NativeRequestState::Requested,
                }),
            ),
            observation(
                "resolve-b",
                20,
                ObservationKind::NativeRequest(agenturm_kernel::native_review::NativeRequest {
                    request_id: "id-b".into(),
                    request_kind: NativeRequestKind::UserInput,
                    state: agenturm_kernel::native_review::NativeRequestState::Closed,
                }),
            ),
        ];
        let summary = summarize(&session, &rows, false);
        let SummaryValue::Known(pending) = &summary.pending_request else {
            panic!("the unresolved sibling request must remain pending");
        };
        assert_eq!(pending.fact.event_id, "request-a");
        let lead = highest(&summary).expect("remaining wait leads");
        assert_eq!(lead.kind, PriorityKind::PendingInput);
        assert_eq!(lead.fact.as_ref().unwrap().event_id, "request-a");

        // Resolving the matching request A clears the summary wait; B was
        // already closed, so no pending lead remains.
        let mut rows = rows;
        rows.push(observation(
            "resolve-a",
            30,
            ObservationKind::NativeRequest(agenturm_kernel::native_review::NativeRequest {
                request_id: "id-a".into(),
                request_kind: NativeRequestKind::Approval,
                state: agenturm_kernel::native_review::NativeRequestState::Closed,
            }),
        ));
        let resolved = summarize(&session, &rows, false);
        assert_eq!(resolved.pending_request, SummaryValue::Absent);
        assert!(
            rank(&resolved)
                .iter()
                .all(|lead| lead.kind != PriorityKind::PendingInput)
        );
    }

    #[test]
    fn priority_active_operation_requires_a_recorded_started_operation() {
        let session = session();
        let rows = vec![
            observation(
                "turn-running",
                10,
                ObservationKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            ),
            observation(
                "command-started",
                20,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "started".into(),
                    operation: None,
                },
            ),
        ];
        let summary = summarize(&session, &rows, false);
        let lead = highest(&summary).unwrap();
        assert_eq!(lead.kind, PriorityKind::ActiveOperation);
        assert_eq!(lead.headline, "Command started");
        assert_eq!(lead.fact.as_ref().unwrap().event_id, "command-started");
        assert!(needs_attention(&summary));

        // A completed turn ends any active operation claim; the started tool
        // event is not promoted to an active operation after the turn ends.
        let mut completed = rows;
        completed.push(observation(
            "turn-end",
            30,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        ));
        let summary = summarize(&session, &completed, false);
        assert!(
            rank(&summary)
                .iter()
                .all(|lead| lead.kind != PriorityKind::ActiveOperation),
            "completed scope has no active operation"
        );
        let lead = highest(&summary).unwrap();
        assert_eq!(lead.kind, PriorityKind::Outcome);
        assert_eq!(lead.headline, "Agent completed");
    }

    #[test]
    fn priority_stale_check_after_later_edit_beats_green_completion() {
        let session = session();
        let rows = vec![
            observation(
                "test-fail",
                10,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "failed".into(),
                },
            ),
            observation(
                "edit-1",
                20,
                ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                    updated: 1,
                    ..Default::default()
                }),
            ),
            observation(
                "test-pass",
                30,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            observation(
                "edit-2",
                40,
                ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                    updated: 1,
                    ..Default::default()
                }),
            ),
            observation(
                "turn-completed",
                50,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ];
        let summary = summarize(&session, &rows, false);
        let SummaryValue::Known(verification) = &summary.verification else {
            panic!("stale verification summarized");
        };
        assert_eq!(verification.status, VerificationStatus::Stale);
        let leads = rank(&summary);
        assert_eq!(leads[0].kind, PriorityKind::StaleCheck, "{leads:?}");
        assert!(leads[0].headline.contains("Checks stale"), "{leads:?}");
        assert!(
            leads.iter().all(|lead| lead.headline != "Agent completed"),
            "a green completion must not echo beside a stale check: {leads:?}"
        );
        assert!(needs_attention(&summary));

        // A fresh pass after the latest edit restores a current result.
        let mut fresh = rows;
        fresh.push(observation(
            "test-fresh",
            45,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ));
        let fresh = summarize(&session, &fresh, false);
        let SummaryValue::Known(verification) = &fresh.verification else {
            panic!("fresh verification summarized");
        };
        assert_eq!(verification.status, VerificationStatus::Passed);
        let lead = highest(&fresh).expect("outcome lead");
        assert_eq!(lead.kind, PriorityKind::Outcome);
        assert_eq!(lead.headline, "Agent completed");
        assert!(
            lead.impact
                .as_deref()
                .is_some_and(|impact| impact.contains("recorded checks passed")),
            "{lead:?}"
        );
    }

    #[test]
    fn priority_unknown_order_never_asserts_a_pass() {
        let session = session();
        for (check_at, edit_at, label) in [(50, 50, "equal timestamp"), (0, 60, "missing time")] {
            let rows = vec![
                observation(
                    "pass",
                    check_at,
                    ObservationKind::Check {
                        category: "test".into(),
                        result: "passed".into(),
                    },
                ),
                observation(
                    "edit",
                    edit_at,
                    ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                        updated: 1,
                        ..Default::default()
                    }),
                ),
                observation(
                    "turn-completed",
                    edit_at.saturating_add(10),
                    ObservationKind::Lifecycle {
                        state: "completed".into(),
                        reason_code: None,
                    },
                ),
            ];
            let summary = summarize(&session, &rows, false);
            let SummaryValue::Known(verification) = &summary.verification else {
                panic!("{label}: verification summarized");
            };
            assert_eq!(verification.status, VerificationStatus::Unknown, "{label}");
            let leads = rank(&summary);
            assert!(
                leads
                    .iter()
                    .all(|lead| lead.kind != PriorityKind::StaleCheck),
                "{label}: unknown ordering is not a proven stale pass: {leads:?}"
            );
            let lead = highest(&summary).expect("outcome lead");
            assert_eq!(lead.kind, PriorityKind::Outcome, "{label}");
            assert_eq!(lead.headline, "Agent completed", "{label}");
            assert!(
                lead.impact
                    .as_deref()
                    .is_some_and(|impact| impact.contains("not established")),
                "{label}: {lead:?}"
            );
            assert!(
                !lead.row_value().contains("recorded checks passed"),
                "{label}: unordered pass claimed as current"
            );
        }
    }

    #[test]
    fn priority_failed_turn_does_not_echo_an_outcome_row() {
        let session = session();
        let rows = vec![observation(
            "turn-failed",
            10,
            ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: Some("provider_raw_reason_code".into()),
            },
        )];
        let summary = summarize(&session, &rows, false);
        let leads = rank(&summary);
        assert_eq!(leads.len(), 1, "{leads:?}");
        assert_eq!(leads[0].kind, PriorityKind::OpenFailure);
        assert_eq!(leads[0].headline, "Agent turn failed");
        assert!(
            !leads[0].row_value().contains("provider_raw_reason_code"),
            "raw reason codes stay off the lead"
        );
    }
}
