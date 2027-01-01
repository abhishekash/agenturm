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
use agenturm_kernel::verification_outcome::OutcomeScopeKey;
use agenturm_kernel::work_summary::{
    ActionResult, CheckResult, FactRef, OutcomeState, WorkActionKind,
};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationKind, ObservationPosition, ReadSnapshot,
    is_lifecycle_state,
};

use super::verification::{self, CheckRecovery};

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

/// Why a linked or apparent later pass does not establish recovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecoveryBlocker {
    /// A compatible change in the same exact scope was recorded after the pass.
    LaterChange,
    /// Recorded times tie or are missing, so the pass cannot be ordered.
    OrderingUnknown,
    /// Earlier retained observations or attempt signals were truncated.
    IncompleteHistory,
    /// An interrupted execution was recorded at or after the pass.
    InterruptedExecution,
    /// A failed check has no comparable passing check of the same category.
    IncomparableEvidence,
}

impl RecoveryBlocker {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::LaterChange => "later change after pass",
            Self::OrderingUnknown => "ordering unknown",
            Self::IncompleteHistory => "incomplete history",
            Self::InterruptedExecution => "interrupted execution",
            Self::IncomparableEvidence => "incomparable later success",
        }
    }
}

/// Recorded lifecycle outcome for one exact scope, kept separate from
/// operation recovery. A completed run stays completed even when an earlier
/// operation failed without a linked retry; an unresolved operation never
/// rewrites the run outcome to failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecordedSessionOutcome {
    pub scope: OutcomeScopeKey,
    pub state: OutcomeState,
    pub recorded_state: String,
    pub reason_code: Option<String>,
    pub fact: FactRef,
}

impl RecordedSessionOutcome {
    pub(crate) fn is_completed(&self) -> bool {
        self.state == OutcomeState::Completed
    }

    pub(crate) fn is_run_failure(&self) -> bool {
        self.state.is_failure()
    }
}

/// Typed exact target for the primary Overview action when operation recovery
/// is not established. Every identity component comes from the recorded
/// original failure fact; missing optional identities stay `None` and are
/// never filled from a sibling worker, turn or later attempt.
///
/// `operation_label` and `cause_label` are safe bounded metadata labels only:
/// never a raw command, prompt, path, argument or output text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IncidentTarget {
    pub source_id: ExtensionId,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: Option<String>,
    pub event_id: String,
    pub revision: u32,
    pub snapshot_id: Option<ReadSnapshot>,
    pub observed_at_unix_ns: Option<u64>,
    /// Safe operation/occurrence label (for example "Shell command" or
    /// "Check · test").
    pub operation_label: String,
    /// Best known safe cause established by the same operation or scope.
    pub cause_label: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Incident {
    pub decision: DecisionIncident,
    pub causes: Vec<IncidentCause>,
    pub recovery: IncidentRecovery,
    pub session_outcome: Option<RecordedSessionOutcome>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IncidentPage {
    pub snapshot_id: Option<ReadSnapshot>,
    pub page_truncated: bool,
    pub incidents: Vec<Incident>,
    pub session_outcomes: Vec<RecordedSessionOutcome>,
    pub unbound_signals: Vec<FactRef>,
    pub coverage: DecisionIncidentCoverage,
}

fn signal_operation_label(signals: &[IncidentSignal]) -> String {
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

impl Incident {
    pub(crate) fn state(&self) -> IncidentState {
        self.recovery.state
    }

    pub(crate) fn is_unresolved(&self) -> bool {
        self.state() == IncidentState::Unresolved
    }

    pub(crate) fn is_recovered(&self) -> bool {
        self.state() == IncidentState::Recovered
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
        signal_operation_label(&self.decision.original.signals)
    }

    pub(crate) fn has_established_cause(&self) -> bool {
        !self.causes.is_empty()
    }

    pub(crate) fn cause_labels(&self) -> impl Iterator<Item = &str> {
        self.causes.iter().map(|cause| cause.label.as_str())
    }

    /// Recorded run outcome for this exact scope, separate from operation
    /// recovery. `None` when no lifecycle outcome was retained for the scope.
    pub(crate) fn session_outcome(&self) -> Option<&RecordedSessionOutcome> {
        self.session_outcome.as_ref()
    }

    /// True when an unresolved earlier operation belongs to a recorded
    /// completed run. The run stays completed; the operation recovery remains
    /// unknown and is not a current failed run.
    pub(crate) fn is_historical_in_completed_run(&self) -> bool {
        self.is_unresolved()
            && self
                .session_outcome
                .as_ref()
                .is_some_and(RecordedSessionOutcome::is_completed)
    }

    /// Typed exact target for the primary Overview action. Present only while
    /// operation recovery is unresolved; a comparable later pass removes it.
    pub(crate) fn target(&self) -> Option<IncidentTarget> {
        if self.is_unresolved() {
            IncidentTarget::build(&self.decision, &self.causes)
        } else {
            None
        }
    }
}

impl IncidentTarget {
    fn build(decision: &DecisionIncident, causes: &[IncidentCause]) -> Option<Self> {
        let fact = &decision.original.fact;
        let session_id = fact
            .session_id
            .clone()
            .or_else(|| Some(decision.scope.session_id.clone()))?;
        Some(Self {
            source_id: fact.source_id.clone(),
            session_id,
            worker_id: fact.worker_id.clone(),
            turn_id: fact.turn_id.clone(),
            operation_id: fact.operation_id.clone(),
            event_id: fact.event_id.clone(),
            revision: fact.revision,
            snapshot_id: fact.snapshot_id.or(decision.snapshot_id),
            observed_at_unix_ns: fact.observed_at_unix_ns,
            operation_label: signal_operation_label(&decision.original.signals),
            cause_label: causes.first().map(|cause| cause.label.clone()),
        })
    }

    fn decision_causes(decision: &DecisionIncident) -> Vec<IncidentCause> {
        let mut causes = Vec::new();
        for signal in &decision.original.signals {
            if signal.outcome() == IncidentResult::Failed
                && let Some(cause) = signal_cause(signal)
            {
                push_cause(&mut causes, cause);
            }
        }
        causes
    }

    /// Accessor from one kernel unresolved incident decision. Returns `None`
    /// when the decision has a linked recovery; uses the best safe cause
    /// established by the original failed signals.
    pub(crate) fn from_decision(decision: &DecisionIncident) -> Option<Self> {
        if decision.state != IncidentState::Unresolved {
            return None;
        }
        Self::build(decision, &Self::decision_causes(decision))
    }

    /// Accessor from one incident decision plus retained evidence. Applies the
    /// same conservative recovery guards as [`group_incidents`] (later edit,
    /// unknown ordering, incomplete history, interrupted execution) before
    /// returning a target.
    pub(crate) fn from_decision_with_evidence(
        decision: &DecisionIncident,
        evidence: &[&Observation],
        page_truncated: bool,
    ) -> Option<Self> {
        let rows = latest_observations(evidence);
        let recovery = assess_recovery(decision, &rows, page_truncated);
        if recovery.state != IncidentState::Unresolved {
            return None;
        }
        let causes = collect_causes(decision, &rows);
        Self::build(decision, &causes)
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

    /// Recorded run outcome for one exact scope, never overwritten by an
    /// unresolved operation in that scope.
    pub(crate) fn session_outcome(
        &self,
        scope: &OutcomeScopeKey,
    ) -> Option<&RecordedSessionOutcome> {
        self.session_outcomes
            .iter()
            .find(|outcome| &outcome.scope == scope)
    }

    /// Typed exact target for the newest unresolved incident, intended as the
    /// primary Overview action. Returns `None` when no incident is unresolved.
    pub(crate) fn primary_target(&self) -> Option<IncidentTarget> {
        self.incidents
            .iter()
            .filter(|incident| incident.is_unresolved())
            .max_by_key(|incident| {
                (
                    incident.observed_at_unix_ns().unwrap_or(0),
                    incident.original_fact().event_id.as_str(),
                    incident.original_fact().revision,
                )
            })
            .and_then(Incident::target)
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

fn recorded_session_outcomes(
    rows: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
) -> Vec<RecordedSessionOutcome> {
    let mut latest: BTreeMap<OutcomeScopeKey, RecordedSessionOutcome> = BTreeMap::new();
    for &row in rows {
        let ObservationKind::Lifecycle { state, reason_code } = &row.kind else {
            continue;
        };
        if !is_lifecycle_state(state) {
            continue;
        }
        let Some(scope) = OutcomeScopeKey::from_observation(row) else {
            continue;
        };
        latest.insert(
            scope.clone(),
            RecordedSessionOutcome {
                scope,
                state: OutcomeState::from_recorded_state(state),
                recorded_state: state.clone(),
                reason_code: reason_code.clone(),
                fact: FactRef::from_observation(row, snapshot_id),
            },
        );
    }
    latest.into_values().collect()
}

/// Group admitted observations into incidents using exact identity rules,
/// retaining established causes and exact source/revision/snapshot facts.
/// Recovery is verified conservatively against retained evidence and recorded
/// session outcomes stay separate per exact scope.
pub(crate) fn group_incidents(
    evidence: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> IncidentPage {
    let reduction: DecisionIncidentReduction =
        reduce_decision_incidents(evidence, snapshot_id, page_truncated);
    let rows = latest_observations(evidence);
    let session_outcomes = recorded_session_outcomes(&rows, snapshot_id);
    let incidents = reduction
        .incidents
        .into_iter()
        .map(|mut decision| {
            let causes = collect_causes(&decision, &rows);
            let recovery = assess_recovery(&decision, &rows, page_truncated);
            decision.state = recovery.state;
            let session_outcome = session_outcomes
                .iter()
                .find(|outcome| outcome.scope == decision.scope)
                .cloned();
            Incident {
                decision,
                causes,
                recovery,
                session_outcome,
            }
        })
        .collect();
    IncidentPage {
        snapshot_id: reduction.snapshot_id,
        page_truncated: reduction.page_truncated,
        incidents,
        session_outcomes,
        unbound_signals: reduction.unbound_signals,
        coverage: reduction.coverage,
    }
}

/// Scoped recovery summary separated from the original failure time and the
/// recorded run outcome. A later passing attempt clears an incident only when
/// the kernel linked it to the same exact scope and check/operation identity
/// with known order and the retained evidence still supports that pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IncidentRecovery {
    pub state: IncidentState,
    pub failure_at_unix_ns: Option<u64>,
    pub recovered_at_unix_ns: Option<u64>,
    pub recovery_scope: Option<OutcomeScopeKey>,
    pub recovery_fact: Option<FactRef>,
    /// Set when an apparent later pass was rejected by conservative recovery
    /// checks; `None` when no comparable pass was linked at all.
    pub blocker: Option<RecoveryBlocker>,
}

fn unresolved_recovery(
    decision: &DecisionIncident,
    blocker: Option<RecoveryBlocker>,
) -> IncidentRecovery {
    IncidentRecovery {
        state: IncidentState::Unresolved,
        failure_at_unix_ns: decision.observed_at_unix_ns,
        recovered_at_unix_ns: None,
        recovery_scope: None,
        recovery_fact: None,
        blocker,
    }
}

fn check_recovery_blocker(recovery: CheckRecovery) -> Option<RecoveryBlocker> {
    match recovery {
        CheckRecovery::CurrentPass => None,
        CheckRecovery::MissingPass | CheckRecovery::OrderingUnknown => {
            Some(RecoveryBlocker::OrderingUnknown)
        }
        CheckRecovery::IncompleteHistory => Some(RecoveryBlocker::IncompleteHistory),
        CheckRecovery::LaterChange => Some(RecoveryBlocker::LaterChange),
        CheckRecovery::InterruptedExecution => Some(RecoveryBlocker::InterruptedExecution),
    }
}

fn assess_recovery(
    decision: &DecisionIncident,
    rows: &[&Observation],
    page_truncated: bool,
) -> IncidentRecovery {
    if decision.state != IncidentState::Recovered {
        // The kernel already refused to link a later pass. Absence of a
        // linked retry leaves recovery unknown; it never proves a failed run.
        return unresolved_recovery(decision, None);
    }
    if page_truncated
        || decision.later_attempts_truncated
        || decision.evidence_truncated
        || decision.original.signals_truncated
        || decision
            .later_attempts
            .iter()
            .any(|attempt| attempt.signals_truncated)
    {
        return unresolved_recovery(decision, Some(RecoveryBlocker::IncompleteHistory));
    }
    let Some(attempt) = decision
        .later_attempts
        .iter()
        .find(|attempt| attempt.outcome == IncidentResult::Passed)
    else {
        return unresolved_recovery(decision, None);
    };
    // Every failed check category needs a comparable passing check of the
    // same category in the linked attempt. A shell success or another
    // category cannot stand in for a failed check.
    let failed_categories: Vec<&str> = decision
        .original
        .signals
        .iter()
        .filter_map(|signal| match signal {
            IncidentSignal::Check {
                category,
                result: CheckResult::Failed,
                ..
            } => Some(category.as_str()),
            _ => None,
        })
        .collect();
    for category in failed_categories {
        let passing = attempt.signals.iter().find_map(|signal| match signal {
            IncidentSignal::Check {
                category: pass_category,
                result: CheckResult::Passed,
                fact,
            } if pass_category == category => Some(fact),
            _ => None,
        });
        let Some(pass_fact) = passing else {
            return unresolved_recovery(decision, Some(RecoveryBlocker::IncomparableEvidence));
        };
        let evidence =
            verification::check_recovery(rows, &decision.scope, pass_fact, page_truncated);
        if let Some(blocker) = check_recovery_blocker(evidence) {
            return unresolved_recovery(decision, Some(blocker));
        }
    }
    IncidentRecovery {
        state: IncidentState::Recovered,
        failure_at_unix_ns: decision.observed_at_unix_ns,
        recovered_at_unix_ns: attempt.observed_at_unix_ns,
        recovery_scope: Some(attempt.scope.clone()),
        recovery_fact: Some(attempt.fact.clone()),
        blocker: None,
    }
}

impl Incident {
    pub(crate) fn recovery(&self) -> IncidentRecovery {
        self.recovery.clone()
    }

    pub(crate) fn recovery_label(&self) -> &'static str {
        if self.is_recovered() {
            "Recovered"
        } else {
            "Unresolved"
        }
    }
}

/// One failure occurrence prepared for the investigation/recorded-failure
/// surface. It keeps exact event position, scope and established cause only;
/// a missing cause stays absent instead of being inferred from completion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecentFailure {
    /// Opaque UI grouping key shared by linked signal rows of one incident.
    pub incident_id: String,
    pub position: ObservationPosition,
    pub state: IncidentState,
    pub operation: String,
    pub causes: Vec<String>,
    pub failure_at_unix_ns: Option<u64>,
    pub recovered_at_unix_ns: Option<u64>,
    pub recovered_position: Option<ObservationPosition>,
}

fn fact_position(fact: &FactRef, snapshot_id: ReadSnapshot) -> ObservationPosition {
    ObservationPosition {
        observed_at_unix_ns: fact.observed_at_unix_ns.unwrap_or(0),
        harness_id: fact.source_id.as_str().into(),
        event_id: fact.event_id.clone(),
        revision: fact.revision,
        snapshot_id: fact.snapshot_id.unwrap_or(snapshot_id),
    }
}

impl IncidentPage {
    /// Failure rows for the recent-failures surface, newest first. Each exact
    /// signal position keeps the incident's recovery state and causes.
    pub(crate) fn recent_failures(&self, snapshot_id: ReadSnapshot) -> Vec<RecentFailure> {
        let mut failures = Vec::new();
        for incident in &self.incidents {
            let recovery = incident.recovery();
            let operation = incident.operation_label();
            let causes: Vec<String> = incident.cause_labels().map(str::to_owned).collect();
            let recovered_position = recovery
                .recovery_fact
                .as_ref()
                .map(|fact| fact_position(fact, snapshot_id));
            let mut facts: Vec<&FactRef> = incident
                .decision
                .original
                .signals
                .iter()
                .map(|signal| signal.fact())
                .collect();
            if !facts.contains(&&incident.decision.original.fact) {
                facts.push(&incident.decision.original.fact);
            }
            let incident_id = format!(
                "{}:{}:{}",
                incident.original_fact().source_id.as_str(),
                incident.original_fact().event_id,
                incident.original_fact().revision
            );
            for fact in facts {
                failures.push(RecentFailure {
                    incident_id: incident_id.clone(),
                    position: fact_position(fact, snapshot_id),
                    state: recovery.state,
                    operation: operation.clone(),
                    causes: causes.clone(),
                    failure_at_unix_ns: recovery.failure_at_unix_ns,
                    recovered_at_unix_ns: recovery.recovered_at_unix_ns,
                    recovered_position: recovered_position.clone(),
                });
            }
        }
        failures.sort_by(|left, right| {
            (
                right.position.observed_at_unix_ns,
                right.position.event_id.as_str(),
                right.position.revision,
            )
                .cmp(&(
                    left.position.observed_at_unix_ns,
                    left.position.event_id.as_str(),
                    left.position.revision,
                ))
        });
        failures
    }

    pub(crate) fn latest_failure(&self, snapshot_id: ReadSnapshot) -> Option<RecentFailure> {
        self.recent_failures(snapshot_id).into_iter().next()
    }
}

/// One exact occurrence inside an impact group. Different sessions, workers,
/// turns or operations stay distinct entries with their own identities.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IncidentOccurrence {
    pub position: ObservationPosition,
    pub fact: FactRef,
    pub scope: OutcomeScopeKey,
    pub state: IncidentState,
    pub operation: String,
    pub causes: Vec<String>,
    pub recovered_at_unix_ns: Option<u64>,
}

/// Incidents grouped by actionable failure impact for "where else did this
/// occur". Grouping never merges occurrences across exact scopes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IncidentImpactGroup {
    pub impact: String,
    pub occurrences: Vec<IncidentOccurrence>,
}

impl IncidentPage {
    pub(crate) fn impact_groups(&self, snapshot_id: ReadSnapshot) -> Vec<IncidentImpactGroup> {
        let mut grouped: BTreeMap<String, Vec<IncidentOccurrence>> = BTreeMap::new();
        for incident in &self.incidents {
            let recovery = incident.recovery();
            let causes: Vec<String> = incident.cause_labels().map(str::to_owned).collect();
            let impact = causes
                .first()
                .cloned()
                .unwrap_or_else(|| incident.operation_label());
            grouped.entry(impact).or_default().push(IncidentOccurrence {
                position: fact_position(incident.original_fact(), snapshot_id),
                fact: incident.original_fact().clone(),
                scope: incident.decision.scope.clone(),
                state: recovery.state,
                operation: incident.operation_label(),
                causes,
                recovered_at_unix_ns: recovery.recovered_at_unix_ns,
            });
        }
        let mut groups: Vec<IncidentImpactGroup> = grouped
            .into_iter()
            .map(|(impact, mut occurrences)| {
                occurrences.sort_by(|left, right| {
                    (
                        right.position.observed_at_unix_ns,
                        right.position.event_id.as_str(),
                        right.position.revision,
                    )
                        .cmp(&(
                            left.position.observed_at_unix_ns,
                            left.position.event_id.as_str(),
                            left.position.revision,
                        ))
                });
                IncidentImpactGroup {
                    impact,
                    occurrences,
                }
            })
            .collect();
        groups.sort_by(|left, right| {
            let left_time = left
                .occurrences
                .first()
                .map_or(0, |occurrence| occurrence.position.observed_at_unix_ns);
            let right_time = right
                .occurrences
                .first()
                .map_or(0, |occurrence| occurrence.position.observed_at_unix_ns);
            (right_time, left.impact.as_str()).cmp(&(left_time, right.impact.as_str()))
        });
        groups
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
                operation: None,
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
                operation: None,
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

    #[allow(clippy::too_many_arguments)]
    fn check_event(
        id: &str,
        at: u64,
        source: &str,
        session: &str,
        worker: Option<&str>,
        turn: &str,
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
        row.harness_id = ExtensionId::parse(source).unwrap();
        row.identity.session_id = Some(session.into());
        row.identity.worker_id = worker.map(str::to_owned);
        row.identity.turn_id = Some(turn.into());
        row.identity.operation_id = Some(format!("{id}-op"));
        row
    }

    fn ids(page: &IncidentPage, snapshot: ReadSnapshot) -> Vec<IncidentOccurrence> {
        page.impact_groups(snapshot)
            .into_iter()
            .flat_map(|group| group.occurrences)
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn scoped_event(
        id: &str,
        at: u64,
        source: &str,
        session: &str,
        worker: Option<&str>,
        turn: &str,
        kind: ObservationKind,
    ) -> Observation {
        let mut row = event(id, at, kind);
        row.harness_id = ExtensionId::parse(source).unwrap();
        row.identity.session_id = Some(session.into());
        row.identity.worker_id = worker.map(str::to_owned);
        row.identity.turn_id = Some(turn.into());
        row.identity.operation_id = None;
        row
    }

    fn edit_event(
        id: &str,
        at: u64,
        source: &str,
        session: &str,
        worker: Option<&str>,
        turn: &str,
    ) -> Observation {
        scoped_event(
            id,
            at,
            source,
            session,
            worker,
            turn,
            ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                updated: 1,
                ..agenturm_kernel::FileEdit::default()
            }),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn lifecycle_event(
        id: &str,
        at: u64,
        source: &str,
        session: &str,
        worker: Option<&str>,
        turn: &str,
        state: &str,
        reason: Option<&str>,
    ) -> Observation {
        scoped_event(
            id,
            at,
            source,
            session,
            worker,
            turn,
            ObservationKind::Lifecycle {
                state: state.into(),
                reason_code: reason.map(str::to_owned),
            },
        )
    }

    #[test]
    fn retry_later_comparable_pass_recovers_and_preserves_original_failure_time() {
        let failed = check_event(
            "failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let passed = check_event(
            "passed",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "passed",
        );
        let page = group(&[failed, passed]);
        assert_eq!(page.incidents.len(), 1);
        let incident = &page.incidents[0];
        assert!(incident.is_recovered());
        assert_eq!(incident.recovery_label(), "Recovered");
        let recovery = incident.recovery();
        assert_eq!(recovery.state, IncidentState::Recovered);
        assert_eq!(recovery.failure_at_unix_ns, Some(10));
        assert_eq!(recovery.recovered_at_unix_ns, Some(20));
        assert_eq!(
            recovery
                .recovery_scope
                .as_ref()
                .map(|scope| scope.worker_id.as_deref()),
            Some(Some("worker-a"))
        );
        let recent = page.recent_failures(9.into());
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].position.observed_at_unix_ns, 10);
        assert_eq!(recent[0].state, IncidentState::Recovered);
        assert_eq!(recent[0].recovered_at_unix_ns, Some(20));
        assert_eq!(
            recent[0].recovered_position.as_ref().unwrap().event_id,
            "passed"
        );
    }

    #[test]
    fn retry_different_suite_never_clears_the_failure() {
        let failed = check_event(
            "failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let other_suite = check_event(
            "build-pass",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "build",
            "passed",
        );
        let page = group(&[failed, other_suite]);
        assert_eq!(page.incidents.len(), 1);
        assert!(page.incidents[0].is_unresolved());
        assert_eq!(page.incidents[0].recovery_label(), "Unresolved");
        assert_eq!(page.incidents[0].recovery().recovered_at_unix_ns, None);
        assert_eq!(
            page.incidents[0].cause_labels().collect::<Vec<_>>(),
            ["Check test failed"]
        );
    }

    #[test]
    fn retry_other_worker_or_turn_pass_never_clears_selected_scope() {
        let failed = check_event(
            "failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let other_worker = check_event(
            "worker-b-pass",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-b"),
            "turn-a",
            "test",
            "passed",
        );
        let other_turn = check_event(
            "turn-b-pass",
            30,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-b",
            "test",
            "passed",
        );
        let page = group(&[failed, other_worker, other_turn]);
        assert_eq!(page.incidents.len(), 1);
        assert!(page.incidents[0].is_unresolved());
        assert_eq!(page.incidents[0].recovery().recovered_at_unix_ns, None);
        let occurrences = ids(&page, 9.into());
        assert_eq!(occurrences.len(), 1);
        assert_eq!(occurrences[0].scope.worker_id.as_deref(), Some("worker-a"));
        assert_eq!(occurrences[0].scope.turn_id.as_deref(), Some("turn-a"));
    }

    #[test]
    fn retry_unordered_or_undated_pass_never_clears_an_incident() {
        for pass_time in [10, 0, 5] {
            let failed = check_event(
                "failed",
                10,
                "harness.fixture",
                "session-a",
                Some("worker-a"),
                "turn-a",
                "test",
                "failed",
            );
            let passed = check_event(
                "passed",
                pass_time,
                "harness.fixture",
                "session-a",
                Some("worker-a"),
                "turn-a",
                "test",
                "passed",
            );
            let page = group(&[failed, passed]);
            assert_eq!(page.incidents.len(), 1, "pass_time={pass_time}");
            assert!(page.incidents[0].is_unresolved(), "pass_time={pass_time}");
            assert_eq!(page.incidents[0].recovery().failure_at_unix_ns, Some(10));
            assert_eq!(page.incidents[0].recovery().recovered_at_unix_ns, None);
        }
    }

    #[test]
    fn occurrences_group_by_impact_across_scopes_without_merging_identities() {
        let first = check_event(
            "first-failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let second = check_event(
            "second-failed",
            20,
            "harness.fixture",
            "session-b",
            Some("worker-b"),
            "turn-b",
            "test",
            "failed",
        );
        let other_impact = check_event(
            "lint-failed",
            30,
            "harness.fixture",
            "session-c",
            Some("worker-c"),
            "turn-c",
            "lint",
            "failed",
        );
        let page = group(&[first, second, other_impact]);
        let groups = page.impact_groups(9.into());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].impact, "Check lint failed");
        assert_eq!(groups[0].occurrences.len(), 1);
        let test_group = groups
            .iter()
            .find(|group| group.impact == "Check test failed")
            .unwrap();
        assert_eq!(test_group.occurrences.len(), 2);
        assert_eq!(
            test_group
                .occurrences
                .iter()
                .map(|occurrence| occurrence.position.event_id.as_str())
                .collect::<Vec<_>>(),
            ["second-failed", "first-failed"]
        );
        assert_eq!(
            test_group.occurrences[0].scope.session_id.as_str(),
            "session-b"
        );
        assert_eq!(
            test_group.occurrences[0].scope.worker_id.as_deref(),
            Some("worker-b")
        );
        assert_eq!(
            test_group.occurrences[0].scope.turn_id.as_deref(),
            Some("turn-b")
        );
        assert_eq!(
            test_group.occurrences[1].scope.session_id.as_str(),
            "session-a"
        );
        assert_eq!(
            test_group.occurrences[1].scope.worker_id.as_deref(),
            Some("worker-a")
        );
    }

    #[test]
    fn occurrences_keep_linked_shell_check_pair_as_one_incident_occurrence() {
        let shell = tool_with_operation("shell-linked", 40, "op-linked", "shell", "failed");
        let check = check_with_operation("check-linked", 40, "op-linked", "test", "failed");
        let page = group(&[shell, check]);
        assert_eq!(page.incidents.len(), 1);
        let groups = page.impact_groups(9.into());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].impact, "Check test failed");
        assert_eq!(groups[0].occurrences.len(), 1);
        assert_eq!(groups[0].occurrences[0].position.event_id, "check-linked");
        let recent = page.recent_failures(9.into());
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].position.snapshot_id, 9.into());
        assert!(
            recent
                .iter()
                .any(|row| row.position.event_id == "shell-linked")
        );
        assert!(
            recent
                .iter()
                .any(|row| row.position.event_id == "check-linked")
        );
    }

    #[test]
    fn retry_recent_projection_preserves_old_failure_time_and_selects_latest_unresolved() {
        let old_failed = check_event(
            "old-failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let old_passed = check_event(
            "old-passed",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "passed",
        );
        let newer_failed = check_event(
            "new-failed",
            30,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "lint",
            "failed",
        );
        let page = group(&[old_failed, old_passed, newer_failed]);
        assert_eq!(page.incidents.len(), 2);
        let latest = page.latest_failure(9.into()).unwrap();
        assert_eq!(latest.position.event_id, "new-failed");
        assert_eq!(latest.state, IncidentState::Unresolved);
        assert_eq!(latest.causes, vec!["Check lint failed"]);
        let old = page
            .recent_failures(9.into())
            .into_iter()
            .find(|row| row.position.event_id == "old-failed")
            .unwrap();
        assert_eq!(old.state, IncidentState::Recovered);
        assert_eq!(old.failure_at_unix_ns, Some(10));
        assert_eq!(old.recovered_at_unix_ns, Some(20));
    }

    #[test]
    fn fail_edit_pass_edit_requires_another_check_before_recovery() {
        let failed = check_event(
            "failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let first_edit = edit_event(
            "edit-before-pass",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
        );
        let passed = check_event(
            "passed",
            30,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "passed",
        );
        let later_edit = edit_event(
            "edit-after-pass",
            40,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
        );
        let rows = [
            failed.clone(),
            first_edit.clone(),
            passed.clone(),
            later_edit,
        ];
        let page = group(&rows);
        assert_eq!(page.incidents.len(), 1);
        let incident = &page.incidents[0];
        assert!(incident.is_unresolved());
        assert_eq!(incident.state(), IncidentState::Unresolved);
        let recovery = incident.recovery();
        assert_eq!(recovery.state, IncidentState::Unresolved);
        assert_eq!(recovery.recovered_at_unix_ns, None);
        assert_eq!(recovery.recovery_fact, None);
        assert_eq!(recovery.blocker, Some(RecoveryBlocker::LaterChange));
        let target = incident
            .target()
            .expect("stale pass leaves an exact failure target");
        assert_eq!(target.event_id, "failed");
        assert_eq!(target.cause_label.as_deref(), Some("Check test failed"));

        // Without the later edit, the same pass after the earlier edit is
        // comparable and current.
        let rows = [failed, first_edit, passed];
        let page = group(&rows);
        assert_eq!(page.incidents.len(), 1);
        let incident = &page.incidents[0];
        assert!(incident.is_recovered());
        assert_eq!(incident.recovery().blocker, None);
        assert_eq!(incident.recovery().recovered_at_unix_ns, Some(30));
        assert!(incident.target().is_none());
    }

    #[test]
    fn incomplete_history_never_establishes_recovery() {
        let failed = check_event(
            "failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let passed = check_event(
            "passed",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "passed",
        );
        let refs = [&failed, &passed];
        let page = group_incidents(&refs, Some(9.into()), true);
        assert_eq!(page.incidents.len(), 1);
        let incident = &page.incidents[0];
        assert!(page.page_truncated);
        assert!(incident.is_unresolved());
        assert_eq!(incident.state(), IncidentState::Unresolved);
        let recovery = incident.recovery();
        assert_eq!(recovery.blocker, Some(RecoveryBlocker::IncompleteHistory));
        assert_eq!(recovery.recovered_at_unix_ns, None);
        assert!(incident.target().is_some());

        // The kernel alone links the pass; the evidence-aware accessor keeps
        // the incomplete-history guard.
        let reduction = reduce_decision_incidents(&refs, Some(9.into()), true);
        assert_eq!(reduction.incidents[0].state, IncidentState::Recovered);
        assert!(IncidentTarget::from_decision(&reduction.incidents[0]).is_none());
        assert!(
            IncidentTarget::from_decision_with_evidence(&reduction.incidents[0], &refs, true)
                .is_some()
        );
    }

    #[test]
    fn interrupted_execution_never_recovers_and_outcome_stays_separate() {
        let failed = tool_with_operation("shell-failed", 10, "op-a", "shell", "failed");
        let interrupted =
            tool_with_operation("shell-interrupted", 20, "op-a", "shell", "interrupted");
        let page = group(&[failed, interrupted]);
        assert_eq!(page.incidents.len(), 1);
        let incident = &page.incidents[0];
        assert!(incident.is_unresolved());
        assert_eq!(incident.recovery().blocker, None);
        assert_eq!(incident.recovery().recovered_at_unix_ns, None);
        let causes: Vec<&str> = incident.cause_labels().collect();
        assert!(causes.contains(&"Shell command failed"), "{causes:?}");
        assert!(causes.contains(&"Shell command interrupted"), "{causes:?}");
        assert_eq!(
            incident.target().unwrap().cause_label.as_deref(),
            Some("Shell command failed")
        );

        let failed_check = check_event(
            "check-failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let interrupted_turn = lifecycle_event(
            "turn-interrupted",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "interrupted",
            Some("user_abort"),
        );
        let page = group(&[failed_check, interrupted_turn]);
        assert_eq!(page.incidents.len(), 1);
        let incident = &page.incidents[0];
        assert!(incident.is_unresolved());
        let outcome = incident
            .session_outcome()
            .expect("lifecycle outcome retained");
        assert_eq!(outcome.state, OutcomeState::Interrupted);
        assert!(outcome.is_run_failure());
        assert!(!outcome.is_completed());
    }

    #[test]
    fn historical_failure_in_completed_session_is_not_a_current_failed_run() {
        let failed = check_event(
            "failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let completed = lifecycle_event(
            "completed",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "completed",
            None,
        );
        let page = group(&[failed, completed]);
        assert_eq!(page.incidents.len(), 1);
        let incident = &page.incidents[0];
        assert!(incident.is_unresolved());
        assert_eq!(incident.recovery_label(), "Unresolved");
        assert_eq!(incident.recovery().blocker, None);
        assert!(incident.is_historical_in_completed_run());
        let outcome = incident
            .session_outcome()
            .expect("completed run outcome retained separately");
        assert_eq!(outcome.state, OutcomeState::Completed);
        assert!(outcome.is_completed());
        assert!(!outcome.is_run_failure());
        assert_eq!(
            page.session_outcome(&incident.decision.scope)
                .map(|outcome| outcome.state),
            Some(OutcomeState::Completed)
        );
        assert_eq!(page.session_outcomes.len(), 1);
        let target = incident
            .target()
            .expect("earlier failure remains inspectable");
        assert_eq!(
            target.source_id,
            ExtensionId::parse("harness.fixture").unwrap()
        );
        assert_eq!(target.session_id, "session-a");
        assert_eq!(target.worker_id.as_deref(), Some("worker-a"));
        assert_eq!(target.turn_id.as_deref(), Some("turn-a"));
        assert_eq!(target.operation_id.as_deref(), Some("failed-op"));
        assert_eq!(target.event_id, "failed");
        assert_eq!(target.revision, 0);
        assert_eq!(target.snapshot_id, Some(9.into()));
        assert_eq!(target.observed_at_unix_ns, Some(10));
        assert_eq!(target.operation_label, "Check · test");
        assert_eq!(target.cause_label.as_deref(), Some("Check test failed"));
    }

    #[test]
    fn unresolved_target_keeps_exact_identity_and_primary_selects_newest() {
        let older = check_event(
            "older-failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let newer = check_event(
            "newer-failed",
            30,
            "harness.fixture",
            "session-b",
            Some("worker-b"),
            "turn-b",
            "lint",
            "failed",
        );
        let page = group(&[older.clone(), newer]);
        let target = page.primary_target().expect("newest unresolved target");
        assert_eq!(target.event_id, "newer-failed");
        assert_eq!(target.session_id, "session-b");
        assert_eq!(target.worker_id.as_deref(), Some("worker-b"));
        assert_eq!(target.turn_id.as_deref(), Some("turn-b"));
        assert_eq!(target.operation_id.as_deref(), Some("newer-failed-op"));
        assert_eq!(target.operation_label, "Check · lint");
        assert_eq!(target.cause_label.as_deref(), Some("Check lint failed"));
        assert_eq!(target.snapshot_id, Some(9.into()));

        let reduction = reduce_decision_incidents(&[&older], Some(9.into()), false);
        let decision = &reduction.incidents[0];
        let from_decision = IncidentTarget::from_decision(decision).unwrap();
        assert_eq!(from_decision.event_id, "older-failed");
        assert_eq!(from_decision.operation_label, "Check · test");
        assert_eq!(
            from_decision.cause_label.as_deref(),
            Some("Check test failed")
        );
        assert!(IncidentTarget::from_decision_with_evidence(decision, &[&older], false).is_some());
    }

    #[test]
    fn matched_retry_has_no_primary_target_and_other_success_stays_unresolved() {
        let failed = check_event(
            "failed",
            10,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "failed",
        );
        let passed = check_event(
            "passed",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "test",
            "passed",
        );
        let refs = [&failed, &passed];
        let page = group_incidents(&refs, Some(9.into()), false);
        assert!(page.incidents[0].is_recovered());
        assert!(page.primary_target().is_none());
        let reduction = reduce_decision_incidents(&refs, Some(9.into()), false);
        assert!(IncidentTarget::from_decision(&reduction.incidents[0]).is_none());
        assert!(
            IncidentTarget::from_decision_with_evidence(&reduction.incidents[0], &refs, false)
                .is_none()
        );

        let other_suite = check_event(
            "build-pass",
            20,
            "harness.fixture",
            "session-a",
            Some("worker-a"),
            "turn-a",
            "build",
            "passed",
        );
        let page = group(&[failed, other_suite]);
        assert!(page.incidents[0].is_unresolved());
        assert_eq!(
            page.incidents[0].recovery().blocker,
            None,
            "different category is never linked in the first place"
        );
        assert!(page.primary_target().is_some());
    }
}
