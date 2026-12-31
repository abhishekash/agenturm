//! Provider-neutral incident grouping over admitted observations.
//!
//! The kernel reducer owns the conservative identity rules: shell, check and
//! tool records collapse into one incident only when they share an exact
//! operation identity, and unrelated concurrent records stay separate. This
//! adapter keeps those exact facts and adds only causes that are established
//! by the same operation, diagnostic or turn scope. Missing causes stay absent
//! instead of being inferred from a completion state or another worker.

#![allow(dead_code)] // Registered by the orchestrator after the shared session_evidence module lands.

use std::collections::BTreeMap;

use agenturm_kernel::decision_incidents::{
    DecisionIncident, DecisionIncidentCoverage, DecisionIncidentId, DecisionIncidentReduction,
    IncidentResult, IncidentSignal, IncidentState, reduce_decision_incidents,
};
use agenturm_kernel::work_summary::{ActionResult, CheckResult, FactRef, WorkActionKind};
use agenturm_kernel::{Observation, ObservationKind, ReadSnapshot};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IncidentCauseOrigin {
    /// The failed signal itself recorded its result.
    OperationResult,
    /// A diagnostic error linked by the same exact operation identity.
    LinkedDiagnostic,
    /// A failed or interrupted lifecycle recorded in the same exact scope.
    TurnLifecycle,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IncidentCause {
    pub origin: IncidentCauseOrigin,
    /// Bounded metadata label: never raw command, prompt or tool payload text.
    pub label: String,
    pub fact: Option<FactRef>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Incident {
    pub decision: DecisionIncident,
    pub causes: Vec<IncidentCause>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IncidentPage {
    pub snapshot_id: Option<ReadSnapshot>,
    pub page_truncated: bool,
    pub incidents: Vec<Incident>,
    pub unbound_signals: Vec<FactRef>,
    pub coverage: DecisionIncidentCoverage,
}

impl Incident {
    pub(crate) fn state(&self) -> IncidentState {
        self.decision.state
    }

    pub(crate) fn is_unresolved(&self) -> bool {
        self.decision.is_unresolved()
    }

    pub(crate) fn is_recovered(&self) -> bool {
        self.decision.is_recovered()
    }

    pub(crate) fn id(&self) -> &DecisionIncidentId {
        &self.decision.id
    }

    pub(crate) fn original_fact(&self) -> &FactRef {
        &self.decision.original.fact
    }

    pub(crate) fn observed_at_unix_ns(&self) -> Option<u64> {
        self.decision.observed_at_unix_ns
    }

    /// Count unique recorded signals across the original and later attempts.
    /// Two linked signals for one operation still describe one incident.
    pub(crate) fn signal_count(&self) -> usize {
        let mut facts: Vec<FactRef> = Vec::new();
        let mut push = |fact: &FactRef| {
            if !facts.iter().any(|known| known == fact) {
                facts.push(fact.clone());
            }
        };
        for signal in &self.decision.original.signals {
            push(signal.fact());
        }
        for attempt in &self.decision.later_attempts {
            push(&attempt.fact);
            for signal in &attempt.signals {
                push(signal.fact());
            }
        }
        facts.len()
    }

    /// Neutral operation label derived from the strongest original signal:
    /// one linked shell and check pair is still one shell operation.
    pub(crate) fn operation_label(&self) -> String {
        let signals = &self.decision.original.signals;
        if signals.iter().any(|signal| {
            matches!(
                signal,
                IncidentSignal::Tool {
                    action_kind: WorkActionKind::Command,
                    ..
                }
            )
        }) {
            return "Shell command".into();
        }
        let checks: Vec<&str> = signals
            .iter()
            .filter_map(|signal| match signal {
                IncidentSignal::Check { category, .. } => Some(category.as_str()),
                _ => None,
            })
            .collect();
        if !checks.is_empty() {
            return format!("Check · {}", checks.join(", "));
        }
        if signals
            .iter()
            .any(|signal| matches!(signal, IncidentSignal::McpCall { .. }))
        {
            return "MCP call".into();
        }
        if signals.iter().any(|signal| {
            matches!(
                signal,
                IncidentSignal::Tool {
                    action_kind: WorkActionKind::FileOperation,
                    ..
                }
            )
        }) {
            return "File tool".into();
        }
        "Tool".into()
    }

    pub(crate) fn has_established_cause(&self) -> bool {
        !self.causes.is_empty()
    }

    pub(crate) fn cause_labels(&self) -> impl Iterator<Item = &str> {
        self.causes.iter().map(|cause| cause.label.as_str())
    }
}

impl IncidentPage {
    pub(crate) fn unresolved(&self) -> impl Iterator<Item = &Incident> {
        self.incidents
            .iter()
            .filter(|incident| incident.is_unresolved())
    }

    pub(crate) fn recovered(&self) -> impl Iterator<Item = &Incident> {
        self.incidents
            .iter()
            .filter(|incident| incident.is_recovered())
    }

    /// Find the one incident that owns an exact fact reference (original,
    /// later attempt or evidence).
    pub(crate) fn incident_for_fact(&self, fact: &FactRef) -> Option<&Incident> {
        self.incidents.iter().find(|incident| {
            incident.decision.original.fact == *fact
                || incident
                    .decision
                    .later_attempts
                    .iter()
                    .any(|attempt| attempt.fact == *fact)
                || incident
                    .decision
                    .evidence
                    .iter()
                    .any(|reference| reference.fact == *fact)
        })
    }
}

fn latest_observations<'a>(evidence: &[&'a Observation]) -> Vec<&'a Observation> {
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

fn action_noun(kind: WorkActionKind) -> &'static str {
    match kind {
        WorkActionKind::Command => "Shell command",
        WorkActionKind::FileOperation => "File tool",
        WorkActionKind::Mcp => "MCP tool",
        _ => "Tool",
    }
}

fn action_result_label(result: ActionResult) -> Option<&'static str> {
    match result {
        ActionResult::Failed => Some("failed"),
        ActionResult::Denied => Some("denied"),
        ActionResult::Interrupted => Some("interrupted"),
        _ => None,
    }
}

fn signal_cause(signal: &IncidentSignal) -> Option<IncidentCause> {
    match signal {
        IncidentSignal::Tool {
            action_kind,
            result,
            fact,
        } => Some(IncidentCause {
            origin: IncidentCauseOrigin::OperationResult,
            label: format!(
                "{} {}",
                action_noun(*action_kind),
                action_result_label(*result)?
            ),
            fact: Some(fact.clone()),
        }),
        IncidentSignal::McpCall { result, fact } => Some(IncidentCause {
            origin: IncidentCauseOrigin::OperationResult,
            label: format!("MCP call {}", action_result_label(*result)?),
            fact: Some(fact.clone()),
        }),
        IncidentSignal::Check {
            category,
            result,
            fact,
        } => {
            if *result != CheckResult::Failed {
                return None;
            }
            Some(IncidentCause {
                origin: IncidentCauseOrigin::OperationResult,
                label: format!("Check {category} failed"),
                fact: Some(fact.clone()),
            })
        }
    }
}

fn bounded_label(value: &str, fallback: &str) -> String {
    let cleaned: String = value
        .chars()
        .filter(|ch| !ch.is_control())
        .take(128)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.into()
    } else {
        trimmed.to_owned()
    }
}

fn push_cause(causes: &mut Vec<IncidentCause>, cause: IncidentCause) {
    if causes
        .iter()
        .any(|existing| existing.origin == cause.origin && existing.label == cause.label)
    {
        return;
    }
    causes.push(cause);
}

fn collect_causes(incident: &DecisionIncident, rows: &[&Observation]) -> Vec<IncidentCause> {
    let mut causes = Vec::new();
    for signal in &incident.original.signals {
        if signal.outcome() == IncidentResult::Failed
            && let Some(cause) = signal_cause(signal)
        {
            push_cause(&mut causes, cause);
        }
    }

    let operation_id = incident
        .operation
        .as_ref()
        .map(|key| key.operation_id.as_str());

    for &row in rows {
        let Some(scope) =
            agenturm_kernel::verification_outcome::OutcomeScopeKey::from_observation(row)
        else {
            continue;
        };
        if scope != incident.scope {
            continue;
        }
        let fact = FactRef::from_observation(row, incident.snapshot_id);
        match &row.kind {
            ObservationKind::Diagnostic { code, severity }
                if severity == "error"
                    && operation_id.is_some()
                    && row.identity.operation_id.as_deref() == operation_id =>
            {
                push_cause(
                    &mut causes,
                    IncidentCause {
                        origin: IncidentCauseOrigin::LinkedDiagnostic,
                        label: format!("Diagnostic {}", bounded_label(code, "error")),
                        fact: Some(fact),
                    },
                );
            }
            ObservationKind::Lifecycle { state, .. }
                if matches!(state.as_str(), "failed" | "interrupted") =>
            {
                let reason = match &row.kind {
                    ObservationKind::Lifecycle { reason_code, .. } => reason_code.as_deref(),
                    _ => None,
                };
                push_cause(
                    &mut causes,
                    IncidentCause {
                        origin: IncidentCauseOrigin::TurnLifecycle,
                        label: bounded_label(&super::lifecycle(state, reason), state),
                        fact: Some(fact),
                    },
                );
            }
            _ => {}
        }
    }
    causes
}

/// Group admitted observations into incidents using exact identity rules,
/// retaining established causes and exact source/revision/snapshot facts.
pub(crate) fn group_incidents(
    evidence: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> IncidentPage {
    let reduction: DecisionIncidentReduction =
        reduce_decision_incidents(evidence, snapshot_id, page_truncated);
    let rows = latest_observations(evidence);
    let incidents = reduction
        .incidents
        .into_iter()
        .map(|decision| {
            let causes = collect_causes(&decision, &rows);
            Incident { decision, causes }
        })
        .collect();
    IncidentPage {
        snapshot_id: reduction.snapshot_id,
        page_truncated: reduction.page_truncated,
        incidents,
        unbound_signals: reduction.unbound_signals,
        coverage: reduction.coverage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{ExtensionId, ObservationIdentity};

    fn event(id: &str, at: u64, kind: ObservationKind) -> Observation {
        let mut identity = ObservationIdentity::session("session-a");
        identity.worker_id = Some("worker-a".into());
        identity.turn_id = Some("turn-a".into());
        Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: id.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind,
        }
    }

    fn tool_with_operation(
        id: &str,
        at: u64,
        operation: &str,
        category: &str,
        result: &str,
    ) -> Observation {
        let mut row = event(
            id,
            at,
            ObservationKind::Tool {
                category: category.into(),
                result: result.into(),
            },
        );
        row.identity.operation_id = Some(operation.into());
        row
    }

    fn check_with_operation(
        id: &str,
        at: u64,
        operation: &str,
        category: &str,
        result: &str,
    ) -> Observation {
        let mut row = event(
            id,
            at,
            ObservationKind::Check {
                category: category.into(),
                result: result.into(),
            },
        );
        row.identity.operation_id = Some(operation.into());
        row
    }

    fn group(rows: &[Observation]) -> IncidentPage {
        let refs: Vec<&Observation> = rows.iter().collect();
        group_incidents(&refs, Some(9.into()), false)
    }

    #[test]
    fn linked_shell_and_check_group_into_one_incident_and_keep_cause() {
        let shell = tool_with_operation("shell", 10, "op-a", "shell", "failed");
        let check = check_with_operation("check", 10, "op-a", "test", "failed");
        let page = group(&[shell, check]);
        assert_eq!(page.incidents.len(), 1);
        let incident = &page.incidents[0];
        assert_eq!(incident.state(), IncidentState::Unresolved);
        assert_eq!(incident.operation_label(), "Shell command");
        assert_eq!(incident.signal_count(), 2);
        let causes: Vec<&str> = incident.cause_labels().collect();
        assert!(causes.contains(&"Shell command failed"), "{causes:?}");
        assert!(causes.contains(&"Check test failed"), "{causes:?}");
        assert_eq!(incident.original_fact().event_id, "check");
        assert_eq!(incident.original_fact().snapshot_id, Some(9.into()));
    }

    #[test]
    fn unrelated_concurrent_pair_groups_into_two_incidents() {
        let first = tool_with_operation("shell-a", 20, "op-a", "shell", "failed");
        let first_check = check_with_operation("check-a", 20, "op-a", "test", "failed");
        let second = tool_with_operation("shell-b", 20, "op-b", "shell", "denied");
        let page = group(&[first, first_check, second]);
        assert_eq!(page.incidents.len(), 2);
        assert_eq!(
            page.incidents
                .iter()
                .filter(|incident| incident.operation_label() == "Shell command")
                .count(),
            2
        );
        let denied = page
            .incidents
            .iter()
            .find(|incident| {
                incident
                    .decision
                    .operation
                    .as_ref()
                    .is_some_and(|operation| operation.operation_id == "op-b")
            })
            .unwrap();
        assert_eq!(
            denied.cause_labels().collect::<Vec<_>>(),
            ["Shell command denied"]
        );
    }

    #[test]
    fn records_without_shared_operation_identity_never_group_by_signal_time() {
        let shell = tool_with_operation("shell", 30, "op-a", "shell", "failed");
        let check = check_with_operation("check", 30, "op-b", "test", "failed");
        let no_operation = event(
            "tool-no-op",
            30,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "failed".into(),
            },
        );
        let page = group(&[shell, check, no_operation]);
        assert_eq!(page.incidents.len(), 3);
    }

    #[test]
    fn linked_diagnostic_and_turn_lifecycle_causes_are_retained_without_double_counting_group() {
        let shell = tool_with_operation("shell", 40, "op-a", "shell", "failed");
        let mut diagnostic = event(
            "diagnostic",
            41,
            ObservationKind::Diagnostic {
                code: "compile_error".into(),
                severity: "error".into(),
            },
        );
        diagnostic.identity.operation_id = Some("op-a".into());
        let mut lifecycle = event(
            "lifecycle",
            42,
            ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: Some("network timeout".into()),
            },
        );
        lifecycle.identity.operation_id = None;
        let page = group(&[shell, diagnostic, lifecycle]);
        assert_eq!(page.incidents.len(), 1);
        let incident = &page.incidents[0];
        let causes: Vec<&str> = incident.cause_labels().collect();
        assert!(causes.contains(&"Shell command failed"), "{causes:?}");
        assert!(causes.contains(&"Diagnostic compile_error"), "{causes:?}");
        assert!(
            causes
                .iter()
                .any(|cause| cause.contains("failed") && cause.contains("network timeout")),
            "{causes:?}"
        );
        assert!(incident.has_established_cause());
        assert_eq!(page.unresolved().count(), 1);
        assert_eq!(page.recovered().count(), 0);
    }

    #[test]
    fn unrelated_diagnostic_is_not_attributed_to_an_incident() {
        let shell = tool_with_operation("shell", 50, "op-a", "shell", "failed");
        let mut diagnostic = event(
            "diagnostic-other",
            50,
            ObservationKind::Diagnostic {
                code: "unrelated_error".into(),
                severity: "error".into(),
            },
        );
        diagnostic.identity.operation_id = Some("op-other".into());
        let page = group(&[shell, diagnostic]);
        assert_eq!(page.incidents.len(), 1);
        assert_eq!(
            page.incidents[0].cause_labels().collect::<Vec<_>>(),
            ["Shell command failed"]
        );
    }

    #[test]
    fn incident_lookup_returns_the_single_group_for_a_linked_record() {
        let shell = tool_with_operation("shell", 60, "op-a", "shell", "failed");
        let check = check_with_operation("check", 60, "op-a", "test", "failed");
        let page = group(&[shell, check]);
        let fact = FactRef {
            source_id: ExtensionId::parse("harness.fixture").unwrap(),
            session_id: Some("session-a".into()),
            worker_id: Some("worker-a".into()),
            turn_id: Some("turn-a".into()),
            operation_id: Some("op-a".into()),
            event_id: "check".into(),
            revision: 0,
            observed_at_unix_ns: Some(60),
            snapshot_id: Some(9.into()),
        };
        let incident = page.incident_for_fact(&fact).unwrap();
        assert_eq!(incident.id(), page.incidents[0].id());
    }
}
