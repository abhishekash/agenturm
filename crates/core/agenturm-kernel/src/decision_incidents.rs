//! Pure provider-neutral failed-attempt and recovery incident reducer.
//!
//! This module reduces already admitted operation and check observations into
//! bounded incidents. It is intentionally independent from provider parsers,
//! storage, application adapters and UI projection.
//!
//! An incident preserves the original recorded failure, all later attempts
//! that are reliably linked to it, and whether it is still unresolved or has
//! a proven later passing recovery. Exact references point at the admitted
//! facts and coverage stays explicit.
//!
//! Grouping is deliberately conservative:
//! - signals collapse into one incident only when they share an exact
//!   source/session/worker/turn/operation identity (for example a shell tool
//!   result and its typed check result from one operation);
//! - a retry is linked to a failed incident only through a proven link: the
//!   same exact operation identity, or the same exact check identity
//!   (source/session/worker/turn/category) with one unambiguous failed
//!   incident and one later passing attempt with known chronological order;
//! - siblings, different owners, ambiguous retry sets, missing identities,
//!   missing result output and unknown ordering stay distinct or unresolved;
//! - a passing record from another owner, another check category, a generic
//!   shell command without a shared check identity, or an ambiguous attempt
//!   never clears an error;
//! - the newest visible revision of each source event wins before grouping,
//!   so a recorded correction replaces the superseded value instead of
//!   producing a duplicate or resurrecting an old outcome.
//!
//! Every output field uses existing kernel identities and closed vocabularies:
//! [`OperationKey`], [`OutcomeScopeKey`], [`CheckScopeKey`], [`FactRef`],
//! [`EvidenceReference`], [`ActionResult`] and [`CheckResult`]. No raw command,
//! prompt, path or output text crosses this boundary.

use std::collections::{BTreeMap, BTreeSet};

use crate::evidence_contracts::{EvidenceReference, EvidenceReferenceKind, EvidenceReferenceRole};
use crate::operation_lifecycle::{OperationKey, parse_operation_result};
use crate::verification_outcome::{CheckScopeKey, OutcomeScopeKey, parse_check_result};
use crate::work_summary::{
    ActionResult, CheckResult, CoverageReason, CoverageState, FactRef, WorkActionKind, recorded_time,
};
use crate::{Observation, ObservationKind, ReadSnapshot};

/// Maximum number of incidents retained in one bounded reduction.
pub const MAX_DECISION_INCIDENTS: usize = 64;
/// Maximum number of exact evidence references retained per incident.
pub const MAX_INCIDENT_EVIDENCE_REFS: usize = 8;
/// Maximum number of later attempts retained per incident.
pub const MAX_INCIDENT_LATER_ATTEMPTS: usize = 16;
/// Maximum number of signals retained inside one attempt.
pub const MAX_INCIDENT_ATTEMPT_SIGNALS: usize = 16;
/// Maximum number of unbound signal references retained in the reduction.
pub const MAX_UNBOUND_INCIDENT_SIGNALS: usize = 32;

const MAX_CHECK_CATEGORY_BYTES: usize = 128;

/// Whether a failed incident is still unresolved or has a proven recovery.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum IncidentState {
    Unresolved,
    Recovered,
}

/// Normalized outcome of one operation or check signal. The original typed
/// result remains available on [`IncidentSignal`].
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum IncidentResult {
    Failed,
    Passed,
    Unknown,
}

/// Stable incident identity. An exact operation identity groups every signal
/// proven to belong to that operation; a record without an operation identity
/// stays keyed by its exact source-scoped event identity.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DecisionIncidentId {
    Operation(OperationKey),
    Record {
        scope: OutcomeScopeKey,
        event_id: String,
        revision: u32,
    },
}

/// One admitted operation or check signal. The typed result preserves the
/// existing closed vocabulary; missing or unrecognized output maps to the
/// explicit unknown value rather than a pass or failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IncidentSignal {
    Tool {
        action_kind: WorkActionKind,
        result: ActionResult,
        fact: FactRef,
    },
    McpCall {
        result: ActionResult,
        fact: FactRef,
    },
    Check {
        category: String,
        result: CheckResult,
        fact: FactRef,
    },
}

impl IncidentSignal {
    pub fn outcome(&self) -> IncidentResult {
        match self {
            Self::Tool { result, .. } | Self::McpCall { result, .. } => action_result_outcome(*result),
            Self::Check { result, .. } => check_result_outcome(*result),
        }
    }

    pub fn fact(&self) -> &FactRef {
        match self {
            Self::Tool { fact, .. } | Self::McpCall { fact, .. } | Self::Check { fact, .. } => fact,
        }
    }

    fn reference_kind(&self) -> EvidenceReferenceKind {
        match self {
            Self::Check { .. } => EvidenceReferenceKind::Check,
            Self::Tool { result, .. } | Self::McpCall { result, .. }
                if action_result_outcome(*result) == IncidentResult::Failed =>
            {
                EvidenceReferenceKind::Failure
            }
            Self::Tool { .. } | Self::McpCall { .. } => EvidenceReferenceKind::Outcome,
        }
    }

}

fn action_result_outcome(result: ActionResult) -> IncidentResult {
    if result.is_failure() {
        IncidentResult::Failed
    } else if matches!(
        result,
        ActionResult::Succeeded | ActionResult::Passed | ActionResult::Completed
    ) {
        IncidentResult::Passed
    } else {
        IncidentResult::Unknown
    }
}

fn check_result_outcome(result: CheckResult) -> IncidentResult {
    match result {
        CheckResult::Failed => IncidentResult::Failed,
        CheckResult::Passed => IncidentResult::Passed,
        CheckResult::Unknown => IncidentResult::Unknown,
    }
}

/// One attempt at one operation. The original attempt carries the recorded
/// failure; later attempts carry only reliably linked retries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IncidentAttempt {
    pub operation: Option<OperationKey>,
    pub scope: OutcomeScopeKey,
    pub outcome: IncidentResult,
    pub observed_at_unix_ns: Option<u64>,
    pub fact: FactRef,
    pub signals: Vec<IncidentSignal>,
    pub signals_truncated: bool,
}

/// One bounded failed-attempt incident with exact references.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionIncident {
    pub id: DecisionIncidentId,
    pub scope: OutcomeScopeKey,
    pub operation: Option<OperationKey>,
    pub state: IncidentState,
    pub original: IncidentAttempt,
    pub later_attempts: Vec<IncidentAttempt>,
    pub later_attempts_truncated: bool,
    pub evidence: Vec<EvidenceReference>,
    pub evidence_truncated: bool,
    pub snapshot_id: Option<ReadSnapshot>,
    pub observed_at_unix_ns: Option<u64>,
}

impl DecisionIncident {
    pub fn is_unresolved(&self) -> bool {
        self.state == IncidentState::Unresolved
    }

    pub fn is_recovered(&self) -> bool {
        self.state == IncidentState::Recovered
    }
}

/// Explicit coverage of one bounded incident reduction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionIncidentCoverage {
    pub state: CoverageState,
    pub page_truncated: bool,
    pub incidents_considered: usize,
    pub incidents_retained: usize,
    pub incidents_truncated: bool,
    pub evidence_truncated: bool,
    pub attempts_truncated: bool,
    pub unbound_signals_considered: usize,
    pub unbound_signals_truncated: bool,
    pub reasons: Vec<CoverageReason>,
}

impl DecisionIncidentCoverage {
    pub fn is_complete(&self) -> bool {
        self.state == CoverageState::Complete
            && !self.page_truncated
            && !self.incidents_truncated
            && !self.evidence_truncated
            && !self.attempts_truncated
            && !self.unbound_signals_truncated
            && self.unbound_signals_considered == 0
    }

    pub fn is_partial(&self) -> bool {
        !self.is_complete()
    }

    pub fn has_reason(&self, reason: CoverageReason) -> bool {
        self.reasons.contains(&reason)
    }
}

/// Bounded reduction result: failed-attempt incidents, their explicit
/// coverage, and relevant signals that could not be bound to an exact owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionIncidentReduction {
    pub snapshot_id: Option<ReadSnapshot>,
    pub page_truncated: bool,
    pub incidents: Vec<DecisionIncident>,
    pub unbound_signals: Vec<FactRef>,
    pub coverage: DecisionIncidentCoverage,
}

impl DecisionIncidentReduction {
    pub fn incident(&self, id: &DecisionIncidentId) -> Option<&DecisionIncident> {
        self.incidents.iter().find(|incident| &incident.id == id)
    }

    pub fn unresolved(&self) -> impl Iterator<Item = &DecisionIncident> {
        self.incidents
            .iter()
            .filter(|incident| incident.state == IncidentState::Unresolved)
    }

    pub fn recovered(&self) -> impl Iterator<Item = &DecisionIncident> {
        self.incidents
            .iter()
            .filter(|incident| incident.state == IncidentState::Recovered)
    }
}

struct ParsedSignal {
    signal: IncidentSignal,
    outcome: IncidentResult,
    explicit_unknown: bool,
    check_anchor: Option<CheckScopeKey>,
}

#[derive(Clone)]
struct RawSignal {
    scope: OutcomeScopeKey,
    operation: Option<OperationKey>,
    signal: IncidentSignal,
    outcome: IncidentResult,
    explicit_unknown: bool,
    observed_at: Option<u64>,
    fact: FactRef,
    check_anchor: Option<CheckScopeKey>,
}

struct SignalGroup {
    id: DecisionIncidentId,
    scope: OutcomeScopeKey,
    operation: Option<OperationKey>,
    signals: Vec<RawSignal>,
    has_failure: bool,
    has_explicit_unknown: bool,
    failed_check_anchors: BTreeSet<CheckScopeKey>,
    passed_check_anchors: BTreeSet<CheckScopeKey>,
}

impl SignalGroup {
    fn new(id: DecisionIncidentId, mut signals: Vec<RawSignal>) -> Self {
        signals.sort_by(|left, right| signal_order(left).cmp(&signal_order(right)));
        let scope = signals
            .first()
            .map(|signal| signal.scope.clone())
            .expect("group has at least one signal");
        let operation = signals.first().and_then(|signal| signal.operation.clone());
        let has_failure = signals.iter().any(|signal| signal.outcome == IncidentResult::Failed);
        let has_explicit_unknown = signals.iter().any(|signal| signal.explicit_unknown);
        let mut failed_check_anchors = BTreeSet::new();
        let mut passed_check_anchors = BTreeSet::new();
        for signal in &signals {
            let Some(anchor) = &signal.check_anchor else {
                continue;
            };
            match signal.outcome {
                IncidentResult::Failed => {
                    failed_check_anchors.insert(anchor.clone());
                }
                IncidentResult::Passed => {
                    passed_check_anchors.insert(anchor.clone());
                }
                IncidentResult::Unknown => {}
            }
        }
        Self {
            id,
            scope,
            operation,
            signals,
            has_failure,
            has_explicit_unknown,
            failed_check_anchors,
            passed_check_anchors,
        }
    }
}

fn signal_order(signal: &RawSignal) -> (u64, &str, u32) {
    (
        signal.observed_at.unwrap_or(u64::MAX),
        signal.fact.event_id.as_str(),
        signal.fact.revision,
    )
}

fn observation_order(row: &Observation) -> (u64, &str, &str, u32) {
    (
        row.observed_at_unix_ns,
        row.harness_id.as_str(),
        row.event_id.as_str(),
        row.revision,
    )
}

/// Apply the newest visible revision per source-scoped event identity before
/// grouping so a correction cannot duplicate or resurrect a superseded value.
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
    let mut rows: Vec<&'a Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|&row| observation_order(row));
    rows
}

fn valid_check_category(category: &str) -> bool {
    !category.is_empty()
        && category.len() <= MAX_CHECK_CATEGORY_BYTES
        && !category.chars().any(char::is_control)
}

fn parse_signal(
    row: &Observation,
    scope: &OutcomeScopeKey,
    fact: &FactRef,
) -> Option<ParsedSignal> {
    match &row.kind {
        ObservationKind::Tool { category, result } => {
            let action_kind = match category.as_str() {
                "shell" => WorkActionKind::Command,
                "file" => WorkActionKind::FileOperation,
                "mcp" => WorkActionKind::Mcp,
                _ => WorkActionKind::Tool,
            };
            let result = parse_operation_result(result);
            let outcome = action_result_outcome(result);
            Some(ParsedSignal {
                signal: IncidentSignal::Tool {
                    action_kind,
                    result,
                    fact: fact.clone(),
                },
                outcome,
                explicit_unknown: result == ActionResult::Unknown,
                check_anchor: None,
            })
        }
        ObservationKind::McpCall { result, .. } => {
            let result = parse_operation_result(result);
            let outcome = action_result_outcome(result);
            Some(ParsedSignal {
                signal: IncidentSignal::McpCall {
                    result,
                    fact: fact.clone(),
                },
                outcome,
                explicit_unknown: result == ActionResult::Unknown,
                check_anchor: None,
            })
        }
        ObservationKind::Check { category, result } => {
            if !valid_check_category(category) {
                return None;
            }
            let result = parse_check_result(result);
            let outcome = check_result_outcome(result);
            Some(ParsedSignal {
                signal: IncidentSignal::Check {
                    category: category.clone(),
                    result,
                    fact: fact.clone(),
                },
                outcome,
                explicit_unknown: result == CheckResult::Unknown,
                check_anchor: Some(CheckScopeKey {
                    scope: scope.clone(),
                    check: category.clone(),
                }),
            })
        }
        _ => None,
    }
}

fn exact_operation_key(row: &Observation, scope: &OutcomeScopeKey) -> Option<OperationKey> {
    let mut operation = OperationKey::from_observation(row)?;
    // Use the same normalized optional identity as the exact outcome scope so
    // an empty worker/turn never matches a named one.
    operation.worker_id = scope.worker_id.clone();
    operation.turn_id = scope.turn_id.clone();
    Some(operation)
}

fn is_operation_or_check(row: &Observation) -> bool {
    matches!(
        row.kind,
        ObservationKind::Tool { .. }
            | ObservationKind::McpCall { .. }
            | ObservationKind::Check { .. }
    )
}

fn recorded_bounds<'a>(
    signals: impl Iterator<Item = &'a RawSignal>,
) -> Option<(u64, u64)> {
    let mut minimum = u64::MAX;
    let mut maximum = 0;
    let mut any = false;
    for signal in signals {
        let time = signal.observed_at?;
        any = true;
        minimum = minimum.min(time);
        maximum = maximum.max(time);
    }
    any.then_some((minimum, maximum))
}

fn make_attempt(
    scope: OutcomeScopeKey,
    operation: Option<OperationKey>,
    outcome: IncidentResult,
    primary: &RawSignal,
    signals: Vec<&RawSignal>,
) -> IncidentAttempt {
    let mut clipped: Vec<IncidentSignal> =
        signals.iter().map(|signal| signal.signal.clone()).collect();
    let mut signals_truncated = false;
    if clipped.len() > MAX_INCIDENT_ATTEMPT_SIGNALS {
        signals_truncated = true;
        clipped.truncate(MAX_INCIDENT_ATTEMPT_SIGNALS);
        if !clipped
            .iter()
            .any(|signal| signal.fact() == &primary.fact)
            && let Some(last) = clipped.last_mut()
        {
            *last = primary.signal.clone();
        }
    }
    IncidentAttempt {
        operation,
        scope,
        outcome,
        observed_at_unix_ns: primary.observed_at,
        fact: primary.fact.clone(),
        signals: clipped,
        signals_truncated,
    }
}

fn push_unbound(
    refs: &mut Vec<FactRef>,
    considered: &mut usize,
    truncated: &mut bool,
    fact: &FactRef,
) {
    *considered += 1;
    if refs.iter().any(|existing| existing == fact) {
        return;
    }
    if refs.len() >= MAX_UNBOUND_INCIDENT_SIGNALS {
        *truncated = true;
        return;
    }
    refs.push(fact.clone());
}

struct EvidenceCollector {
    refs: Vec<EvidenceReference>,
    truncated: bool,
}

impl EvidenceCollector {
    fn new() -> Self {
        Self {
            refs: Vec::new(),
            truncated: false,
        }
    }

    fn push(&mut self, kind: EvidenceReferenceKind, fact: &FactRef, role: EvidenceReferenceRole) {
        let reference = EvidenceReference {
            kind,
            fact: fact.clone(),
            role,
        };
        if self.refs.iter().any(|existing| {
            existing.kind == reference.kind
                && existing.fact == reference.fact
                && existing.role == reference.role
        }) {
            return;
        }
        if self.refs.len() >= MAX_INCIDENT_EVIDENCE_REFS {
            self.truncated = true;
            return;
        }
        self.refs.push(reference);
    }

    fn finish(self) -> (Vec<EvidenceReference>, bool) {
        (self.refs, self.truncated)
    }
}

fn incident_order_key(
    incident: &DecisionIncident,
) -> (bool, u64, &DecisionIncidentId) {
    (
        incident.observed_at_unix_ns.is_none(),
        incident.observed_at_unix_ns.unwrap_or(0),
        &incident.id,
    )
}

/// Reduce admitted observations into bounded failed-attempt incidents with
/// original outcomes, reliably linked later attempts, recovery state and exact
/// references. `page_truncated` means the caller's input page omitted older
/// admitted records.
pub fn reduce_decision_incidents(
    evidence: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> DecisionIncidentReduction {
    let rows = latest_rows(evidence);
    let mut groups: BTreeMap<DecisionIncidentId, Vec<RawSignal>> = BTreeMap::new();
    let mut unbound_signals = Vec::new();
    let mut unbound_considered = 0;
    let mut unbound_truncated = false;

    for row in rows {
        if !is_operation_or_check(row) {
            continue;
        }
        let Some(scope) = OutcomeScopeKey::from_observation(row) else {
            push_unbound(
                &mut unbound_signals,
                &mut unbound_considered,
                &mut unbound_truncated,
                &FactRef::from_observation(row, snapshot_id),
            );
            continue;
        };
        let fact = FactRef::from_observation(row, snapshot_id);
        let Some(parsed) = parse_signal(row, &scope, &fact) else {
            push_unbound(
                &mut unbound_signals,
                &mut unbound_considered,
                &mut unbound_truncated,
                &fact,
            );
            continue;
        };
        let operation = exact_operation_key(row, &scope);
        let group_id = match &operation {
            Some(operation) => DecisionIncidentId::Operation(operation.clone()),
            None => DecisionIncidentId::Record {
                scope: scope.clone(),
                event_id: row.event_id.clone(),
                revision: row.revision,
            },
        };
        groups
            .entry(group_id)
            .or_default()
            .push(RawSignal {
                scope,
                operation,
                signal: parsed.signal,
                outcome: parsed.outcome,
                explicit_unknown: parsed.explicit_unknown,
                observed_at: recorded_time(row.observed_at_unix_ns),
                fact,
                check_anchor: parsed.check_anchor,
            });
    }

    let groups: Vec<SignalGroup> = groups
        .into_iter()
        .map(|(id, signals)| SignalGroup::new(id, signals))
        .collect();

    let mut anchor_failures: BTreeMap<CheckScopeKey, Vec<usize>> = BTreeMap::new();
    let mut anchor_passes: BTreeMap<CheckScopeKey, Vec<usize>> = BTreeMap::new();
    for (index, group) in groups.iter().enumerate() {
        for anchor in &group.failed_check_anchors {
            anchor_failures
                .entry(anchor.clone())
                .or_default()
                .push(index);
        }
        if !group.has_failure && !group.has_explicit_unknown {
            for anchor in &group.passed_check_anchors {
                anchor_passes
                    .entry(anchor.clone())
                    .or_default()
                    .push(index);
            }
        }
    }

    // Cross-operation recovery is only linked through an unambiguous check
    // identity: one failed incident, one later passing attempt, known order.
    let mut cross_recovery: BTreeMap<usize, usize> = BTreeMap::new();
    for (index, group) in groups.iter().enumerate() {
        if !group.has_failure || group.failed_check_anchors.len() != 1 {
            continue;
        }
        let anchor = group
            .failed_check_anchors
            .iter()
            .next()
            .expect("single failed check anchor");
        // A passing signal inside the failed operation is handled only by the
        // same-operation rule; never also pair it with a different operation.
        if group.passed_check_anchors.contains(anchor) {
            continue;
        }
        let Some(failed_groups) = anchor_failures.get(anchor) else {
            continue;
        };
        if failed_groups.len() != 1 || failed_groups[0] != index {
            continue;
        }
        let Some(pass_groups) = anchor_passes.get(anchor) else {
            continue;
        };
        if pass_groups.len() != 1 {
            continue;
        }
        let pass_index = pass_groups[0];
        let Some(fail_bounds) = recorded_bounds(
            group
                .signals
                .iter()
                .filter(|signal| signal.outcome == IncidentResult::Failed),
        ) else {
            continue;
        };
        let Some(pass_bounds) = recorded_bounds(groups[pass_index].signals.iter().filter(
            |signal| {
                signal.outcome == IncidentResult::Passed
                    && signal.check_anchor.as_ref() == Some(anchor)
            },
        )) else {
            continue;
        };
        if pass_bounds.0 > fail_bounds.1 {
            cross_recovery.insert(index, pass_index);
        }
    }

    let mut incidents = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        if !group.has_failure {
            continue;
        }
        let failures: Vec<&RawSignal> = group
            .signals
            .iter()
            .filter(|signal| signal.outcome == IncidentResult::Failed)
            .collect();
        let Some(original_failure) = failures.first() else {
            continue;
        };

        let same_operation_recovery = !group.has_explicit_unknown
            && recorded_bounds(
                group
                    .signals
                    .iter()
                    .filter(|signal| signal.outcome == IncidentResult::Failed),
            )
            .zip(recorded_bounds(
                group
                    .signals
                    .iter()
                    .filter(|signal| signal.outcome == IncidentResult::Passed),
            ))
            .is_some_and(|((_, failed_max), (passed_min, _))| passed_min > failed_max);

        let external_recovery = if same_operation_recovery {
            None
        } else {
            cross_recovery.get(&index).copied()
        };

        let mut evidence = EvidenceCollector::new();
        let mut later_attempts = Vec::new();
        let mut later_truncated = false;
        let original_signals: Vec<&RawSignal> = if same_operation_recovery {
            group
                .signals
                .iter()
                .filter(|signal| signal.outcome != IncidentResult::Passed)
                .collect()
        } else {
            group.signals.iter().collect()
        };
        for signal in &original_signals {
            let role = if signal.fact == original_failure.fact {
                EvidenceReferenceRole::Primary
            } else if signal.outcome == IncidentResult::Failed {
                EvidenceReferenceRole::Supporting
            } else if signal.outcome == IncidentResult::Passed {
                EvidenceReferenceRole::Contradicting
            } else {
                EvidenceReferenceRole::Context
            };
            evidence.push(signal.signal.reference_kind(), &signal.fact, role);
        }

        if same_operation_recovery {
            let passes: Vec<&RawSignal> = group
                .signals
                .iter()
                .filter(|signal| signal.outcome == IncidentResult::Passed)
                .collect();
            if let Some(primary) = passes.first() {
                for signal in &passes {
                    evidence.push(
                        signal.signal.reference_kind(),
                        &signal.fact,
                        EvidenceReferenceRole::Supporting,
                    );
                }
                later_attempts.push(make_attempt(
                    group.scope.clone(),
                    group.operation.clone(),
                    IncidentResult::Passed,
                    primary,
                    passes,
                ));
            }
        } else if let Some(pass_index) = external_recovery {
            let pass_group = &groups[pass_index];
            let anchor = group
                .failed_check_anchors
                .iter()
                .next()
                .expect("failed check anchor");
            let pass_signals: Vec<&RawSignal> = pass_group.signals.iter().collect();
            let primary = pass_group
                .signals
                .iter()
                .find(|signal| {
                    signal.outcome == IncidentResult::Passed
                        && signal.check_anchor.as_ref() == Some(anchor)
                })
                .or_else(|| {
                    pass_group
                        .signals
                        .iter()
                        .find(|signal| signal.outcome == IncidentResult::Passed)
                });
            if let Some(primary) = primary {
                for signal in &pass_signals {
                    evidence.push(
                        signal.signal.reference_kind(),
                        &signal.fact,
                        if signal.outcome == IncidentResult::Passed {
                            EvidenceReferenceRole::Supporting
                        } else {
                            EvidenceReferenceRole::Context
                        },
                    );
                }
                later_attempts.push(make_attempt(
                    pass_group.scope.clone(),
                    pass_group.operation.clone(),
                    IncidentResult::Passed,
                    primary,
                    pass_signals,
                ));
            }
        }

        let recovered = same_operation_recovery || external_recovery.is_some();
        let state = if recovered {
            IncidentState::Recovered
        } else {
            IncidentState::Unresolved
        };

        // Bound later attempts. Each attempt is already bounded internally.
        if later_attempts.len() > MAX_INCIDENT_LATER_ATTEMPTS {
            later_truncated = true;
            later_attempts.truncate(MAX_INCIDENT_LATER_ATTEMPTS);
        }

        let mut original_attempt_signals = original_signals;
        if original_attempt_signals.is_empty() {
            original_attempt_signals.push(original_failure);
        }
        let original = make_attempt(
            group.scope.clone(),
            group.operation.clone(),
            IncidentResult::Failed,
            original_failure,
            original_attempt_signals,
        );
        let (evidence_refs, evidence_truncated) = evidence.finish();

        incidents.push(DecisionIncident {
            id: group.id.clone(),
            scope: group.scope.clone(),
            operation: group.operation.clone(),
            state,
            original,
            later_attempts,
            later_attempts_truncated: later_truncated,
            evidence: evidence_refs,
            evidence_truncated,
            snapshot_id: snapshot_id.or(original_failure.fact.snapshot_id),
            observed_at_unix_ns: original_failure.observed_at,
        });
    }

    incidents.sort_by(|left, right| incident_order_key(left).cmp(&incident_order_key(right)));
    let incidents_considered = incidents.len();
    let incidents_truncated = incidents_considered > MAX_DECISION_INCIDENTS;
    if incidents_truncated {
        incidents.truncate(MAX_DECISION_INCIDENTS);
    }
    let incidents_retained = incidents.len();
    let evidence_truncated = incidents.iter().any(|incident| incident.evidence_truncated);
    let attempts_truncated = incidents.iter().any(|incident| {
        incident.later_attempts_truncated
            || incident.original.signals_truncated
            || incident
                .later_attempts
                .iter()
                .any(|attempt| attempt.signals_truncated)
    });

    let mut reasons = Vec::new();
    if page_truncated {
        reasons.push(CoverageReason::EarlierObservationsOmitted);
    }
    if incidents_truncated
        || evidence_truncated
        || attempts_truncated
        || unbound_truncated
        || unbound_considered > 0
    {
        reasons.push(CoverageReason::CollectionLimitReached);
    }
    let partial = page_truncated
        || incidents_truncated
        || evidence_truncated
        || attempts_truncated
        || unbound_truncated
        || unbound_considered > 0;
    let coverage = DecisionIncidentCoverage {
        state: if partial {
            CoverageState::Partial
        } else {
            CoverageState::Complete
        },
        page_truncated,
        incidents_considered,
        incidents_retained,
        incidents_truncated,
        evidence_truncated,
        attempts_truncated,
        unbound_signals_considered: unbound_considered,
        unbound_signals_truncated: unbound_truncated,
        reasons,
    };

    DecisionIncidentReduction {
        snapshot_id,
        page_truncated,
        incidents,
        unbound_signals,
        coverage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExtensionId, ObservationIdentity};

    const SOURCE: &str = "harness.synthetic-kernel-a4";
    const OTHER_SOURCE: &str = "harness.synthetic-kernel-a4-other";
    const SESSION: &str = "kernel-session";
    const OTHER_SESSION: &str = "kernel-other-session";
    const WORKER: &str = "kernel-worker";
    const OTHER_WORKER: &str = "kernel-other-worker";
    const TURN: &str = "kernel-turn";
    const OTHER_TURN: &str = "kernel-other-turn";

    fn base(event_id: &str, at: u64, kind: ObservationKind) -> Observation {
        let mut identity = ObservationIdentity::session(SESSION);
        identity.worker_id = Some(WORKER.into());
        identity.turn_id = Some(TURN.into());
        identity.operation_id = Some("kernel-op".into());
        Observation {
            harness_id: ExtensionId::parse(SOURCE).unwrap(),
            event_id: event_id.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind,
        }
    }

    fn tool(
        event_id: &str,
        at: u64,
        category: &str,
        result: &str,
        operation: Option<&str>,
    ) -> Observation {
        let mut row = base(
            event_id,
            at,
            ObservationKind::Tool {
                category: category.into(),
                result: result.into(),
            },
        );
        row.identity.operation_id = operation.map(str::to_owned);
        row
    }

    fn check(
        event_id: &str,
        at: u64,
        category: &str,
        result: &str,
        operation: Option<&str>,
    ) -> Observation {
        let mut row = base(
            event_id,
            at,
            ObservationKind::Check {
                category: category.into(),
                result: result.into(),
            },
        );
        row.identity.operation_id = operation.map(str::to_owned);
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

    fn with_session(mut row: Observation, session: Option<&str>) -> Observation {
        row.identity.session_id = session.map(str::to_owned);
        row
    }

    fn with_source(mut row: Observation, source: &str) -> Observation {
        row.harness_id = ExtensionId::parse(source).unwrap();
        row
    }

    fn with_revision(mut row: Observation, revision: u32) -> Observation {
        row.revision = revision;
        row
    }

    fn reduce(rows: &[Observation]) -> DecisionIncidentReduction {
        let refs: Vec<&Observation> = rows.iter().collect();
        reduce_decision_incidents(&refs, Some(ReadSnapshot::from(1)), false)
    }

    #[test]
    fn one_operation_with_shell_and_check_signals_counts_once() {
        let rows = vec![
            tool("shell-start", 10, "shell", "started", Some("call-1")),
            tool("shell-fail", 11, "shell", "failed", Some("call-1")),
            check("check-fail", 11, "test", "failed", Some("call-1")),
        ];
        let reduction = reduce(&rows);
        assert_eq!(reduction.incidents.len(), 1);
        let incident = &reduction.incidents[0];
        assert_eq!(incident.state, IncidentState::Unresolved);
        assert_eq!(incident.original.outcome, IncidentResult::Failed);
        assert_eq!(incident.original.fact.event_id, "check-fail");
        assert_eq!(incident.original.signals.len(), 3);
        assert!(incident.original.signals.iter().any(|signal| {
            matches!(
                signal,
                IncidentSignal::Tool {
                    action_kind: WorkActionKind::Command,
                    result: ActionResult::Failed,
                    fact,
                } if fact.event_id == "shell-fail"
            )
        }));
        assert!(incident.original.signals.iter().any(|signal| {
            matches!(
                signal,
                IncidentSignal::Check {
                    category,
                    result: CheckResult::Failed,
                    fact,
                } if category == "test" && fact.event_id == "check-fail"
            )
        }));
        assert!(incident.later_attempts.is_empty());
        assert!(incident.evidence.iter().any(|reference| {
            reference.kind == EvidenceReferenceKind::Check
                && reference.fact.event_id == "check-fail"
                && reference.role == EvidenceReferenceRole::Primary
        }));
        assert!(incident.evidence.iter().any(|reference| {
            reference.kind == EvidenceReferenceKind::Failure
                && reference.fact.event_id == "shell-fail"
                && reference.role == EvidenceReferenceRole::Supporting
        }));
        assert_eq!(
            incident.id,
            DecisionIncidentId::Operation(OperationKey {
                source_id: ExtensionId::parse(SOURCE).unwrap(),
                session_id: SESSION.into(),
                worker_id: Some(WORKER.into()),
                turn_id: Some(TURN.into()),
                operation_id: "call-1".into(),
            })
        );
        assert!(reduction.coverage.is_complete());
    }

    #[test]
    fn linked_retry_after_common_operation_recovers_once() {
        let rows = vec![
            tool("shell-fail", 10, "shell", "failed", Some("call-fail")),
            check("test-fail", 10, "test", "failed", Some("call-fail")),
            tool("shell-pass", 20, "shell", "succeeded", Some("call-pass")),
            check("test-pass", 20, "test", "passed", Some("call-pass")),
        ];
        let reduction = reduce(&rows);
        assert_eq!(reduction.incidents.len(), 1);
        let incident = &reduction.incidents[0];
        assert_eq!(incident.state, IncidentState::Recovered);
        assert!(incident.is_recovered());
        assert_eq!(incident.original.fact.event_id, "shell-fail");
        assert_eq!(incident.original.signals.len(), 2);
        assert_eq!(incident.later_attempts.len(), 1);
        let attempt = &incident.later_attempts[0];
        assert_eq!(attempt.outcome, IncidentResult::Passed);
        assert_eq!(attempt.fact.event_id, "test-pass");
        assert_eq!(attempt.signals.len(), 2);
        assert_eq!(
            attempt.operation.as_ref().map(|key| key.operation_id.as_str()),
            Some("call-pass")
        );
        assert!(incident.evidence.iter().any(|reference| {
            reference.fact.event_id == "test-pass"
                && reference.kind == EvidenceReferenceKind::Check
                && reference.role == EvidenceReferenceRole::Supporting
        }));
        assert!(incident.evidence.iter().any(|reference| {
            reference.fact.event_id == "shell-pass"
                && reference.kind == EvidenceReferenceKind::Outcome
                && reference.role == EvidenceReferenceRole::Supporting
        }));
    }

    #[test]
    fn different_owners_and_unrelated_passes_never_merge_or_clear() {
        // Same operation id under sibling workers and turns stays distinct.
        let worker_rows = vec![
            with_worker(
                tool("a-fail", 10, "shell", "failed", Some("shared-op")),
                Some("worker-a"),
            ),
            with_worker(
                check("a-check-fail", 10, "test", "failed", Some("shared-op")),
                Some("worker-a"),
            ),
            with_worker(
                tool("b-fail", 11, "shell", "failed", Some("shared-op")),
                Some("worker-b"),
            ),
            with_worker(
                with_turn(
                    tool("c-fail", 12, "shell", "failed", Some("shared-op")),
                    Some(OTHER_TURN),
                ),
                Some("worker-a"),
            ),
        ];
        let reduction = reduce(&worker_rows);
        assert_eq!(reduction.incidents.len(), 3);
        assert!(
            reduction
                .incidents
                .iter()
                .all(|incident| incident.state == IncidentState::Unresolved)
        );

        // Same owner and category but unrelated source/session remain distinct.
        let owner_rows = vec![
            tool("source-a-fail", 10, "shell", "failed", Some("op-a")),
            with_source(
                tool("source-b-fail", 11, "shell", "failed", Some("op-a")),
                OTHER_SOURCE,
            ),
            with_session(
                tool("session-b-fail", 12, "shell", "failed", Some("op-a")),
                Some(OTHER_SESSION),
            ),
        ];
        let owners = reduce(&owner_rows);
        assert_eq!(owners.incidents.len(), 3);

        // A later lint pass does not clear a test failure.
        let category_rows = vec![
            check("test-fail", 10, "test", "failed", Some("op-test")),
            check("lint-pass", 20, "lint", "passed", Some("op-lint")),
        ];
        let category = reduce(&category_rows);
        assert_eq!(category.incidents.len(), 1);
        assert_eq!(category.incidents[0].state, IncidentState::Unresolved);
        assert!(category.incidents[0].later_attempts.is_empty());

        // Another worker's later test pass does not clear the first worker's
        // test failure.
        let sibling_rows = vec![
            check("worker-a-test-fail", 10, "test", "failed", Some("op-a")),
            with_worker(
                check("worker-b-test-pass", 20, "test", "passed", Some("op-b")),
                Some(OTHER_WORKER),
            ),
        ];
        let sibling = reduce(&sibling_rows);
        assert_eq!(sibling.incidents.len(), 1);
        assert_eq!(sibling.incidents[0].state, IncidentState::Unresolved);

        // Generic shell success from another operation cannot clear a shell
        // failure without a proven common operation or check identity.
        let shell_rows = vec![
            tool("shell-fail", 10, "shell", "failed", Some("op-1")),
            tool("shell-pass", 20, "shell", "succeeded", Some("op-2")),
        ];
        let shell = reduce(&shell_rows);
        assert_eq!(shell.incidents.len(), 1);
        assert_eq!(shell.incidents[0].state, IncidentState::Unresolved);
    }

    #[test]
    fn ambiguous_retries_remain_distinct() {
        // Two failed test operations and one later passing operation do not
        // let the pass pick an arbitrary failed incident.
        let rows = vec![
            check("test-fail-1", 10, "test", "failed", Some("op-1")),
            check("test-fail-2", 20, "test", "failed", Some("op-2")),
            check("test-pass", 30, "test", "passed", Some("op-3")),
        ];
        let reduction = reduce(&rows);
        assert_eq!(reduction.incidents.len(), 2);
        assert_eq!(reduction.unresolved().count(), 2);
        assert!(reduction.incidents.iter().all(|incident| {
            incident.later_attempts.is_empty()
                && incident.id
                    != DecisionIncidentId::Operation(OperationKey {
                        source_id: ExtensionId::parse(SOURCE).unwrap(),
                        session_id: SESSION.into(),
                        worker_id: Some(WORKER.into()),
                        turn_id: Some(TURN.into()),
                        operation_id: "op-3".into(),
                    })
        }));
        // The pass-only operation is not emitted as a failed incident.
        assert_eq!(reduction.recovered().count(), 0);

        // One failed test operation and two later passing attempts are also
        // ambiguous; the failure stays unresolved.
        let two_passes = vec![
            check("test-fail", 10, "test", "failed", Some("op-1")),
            check("test-pass-a", 20, "test", "passed", Some("op-2")),
            check("test-pass-b", 30, "test", "passed", Some("op-3")),
        ];
        let reduction = reduce(&two_passes);
        assert_eq!(reduction.incidents.len(), 1);
        assert_eq!(reduction.incidents[0].state, IncidentState::Unresolved);

        // The same operation id reused by a passing attempt is an exact link,
        // but the latest passing attempt is still unambiguous.
        let same_op = vec![
            check("test-fail", 10, "test", "failed", Some("op-1")),
            check("test-pass", 20, "test", "passed", Some("op-1")),
        ];
        let reduction = reduce(&same_op);
        assert_eq!(reduction.incidents.len(), 1);
        assert_eq!(reduction.incidents[0].state, IncidentState::Recovered);
    }

    #[test]
    fn revisions_apply_corrections_before_grouping() {
        // A corrected check changes a failure into a pass; the superseded
        // failure revision must not become an incident.
        let rows = vec![
            with_revision(
                check("test-fail", 10, "test", "failed", Some("op-1")),
                0,
            ),
            with_revision(
                check("test-fail", 10, "test", "passed", Some("op-1")),
                1,
            ),
        ];
        let corrected_pass = reduce(&rows);
        assert!(corrected_pass.incidents.is_empty());
        assert!(corrected_pass.coverage.is_complete());

        // A correction from pass to fail produces one failure anchored at the
        // current revision, not both outcomes.
        let rows = vec![
            with_revision(
                check("test-pass", 10, "test", "passed", Some("op-1")),
                0,
            ),
            with_revision(
                check("test-pass", 10, "test", "failed", Some("op-1")),
                1,
            ),
        ];
        let corrected_fail = reduce(&rows);
        assert_eq!(corrected_fail.incidents.len(), 1);
        let incident = &corrected_fail.incidents[0];
        assert_eq!(incident.state, IncidentState::Unresolved);
        assert_eq!(incident.original.fact.revision, 1);
        assert_eq!(incident.original.fact.event_id, "test-pass");
        assert_eq!(incident.original.signals.len(), 1);

        // Correction of the paired shell result removes the duplicate shell
        // failure but cannot erase the still-recorded check failure.
        let rows = vec![
            with_revision(
                tool("shell-result", 10, "shell", "failed", Some("op-1")),
                0,
            ),
            with_revision(
                tool("shell-result", 10, "shell", "succeeded", Some("op-1")),
                1,
            ),
            check("test-fail", 10, "test", "failed", Some("op-1")),
        ];
        let mixed = reduce(&rows);
        assert_eq!(mixed.incidents.len(), 1);
        assert_eq!(mixed.incidents[0].state, IncidentState::Unresolved);
        assert!(
            mixed.incidents[0]
                .original
                .signals
                .iter()
                .any(|signal| matches!(
                    signal,
                    IncidentSignal::Tool {
                        result: ActionResult::Succeeded,
                        fact,
                        ..
                    } if fact.revision == 1
                ))
        );
    }

    #[test]
    fn missing_output_and_unknown_ordering_never_recover() {
        // Missing shell output is unknown, not a pass. It stays alongside the
        // real failure in the same operation and cannot recover it.
        let rows = vec![
            tool("shell-fail", 10, "shell", "failed", Some("op-1")),
            tool("shell-empty", 20, "shell", "", Some("op-1")),
        ];
        let reduction = reduce(&rows);
        assert_eq!(reduction.incidents.len(), 1);
        assert_eq!(reduction.incidents[0].state, IncidentState::Unresolved);
        assert!(reduction.incidents[0].original.signals.iter().any(|signal| {
            matches!(
                signal,
                IncidentSignal::Tool {
                    result: ActionResult::Unknown,
                    fact,
                    ..
                } if fact.event_id == "shell-empty"
            )
        }));

        // A check with unknown result never clears a test failure.
        let rows = vec![
            check("test-fail", 10, "test", "failed", Some("op-1")),
            check("test-unknown", 20, "test", "unknown", Some("op-2")),
        ];
        let reduction = reduce(&rows);
        assert_eq!(reduction.incidents.len(), 1);
        assert_eq!(reduction.incidents[0].state, IncidentState::Unresolved);

        // A later pass with a missing recorded time has unknown ordering and
        // cannot prove recovery.
        let rows = vec![
            check("test-fail", 10, "test", "failed", Some("op-1")),
            check("test-pass", 0, "test", "passed", Some("op-2")),
        ];
        let reduction = reduce(&rows);
        assert_eq!(reduction.incidents.len(), 1);
        assert_eq!(reduction.incidents[0].state, IncidentState::Unresolved);

        // A pass recorded earlier than the failure is not a recovery.
        let rows = vec![
            check("test-pass-before", 5, "test", "passed", Some("op-1")),
            check("test-fail", 10, "test", "failed", Some("op-1")),
        ];
        let reduction = reduce(&rows);
        assert_eq!(reduction.incidents.len(), 1);
        assert_eq!(reduction.incidents[0].state, IncidentState::Unresolved);

        // Unknown-only records are not promoted into false failure incidents.
        let rows = vec![check(
            "test-unknown-only",
            10,
            "test",
            "unknown",
            Some("op-unknown"),
        )];
        let reduction = reduce(&rows);
        assert!(reduction.incidents.is_empty());
    }

    #[test]
    fn missing_owner_is_unbound_and_partial_coverage_is_explicit() {
        let rows = vec![
            with_session(
                check("test-fail-no-session", 10, "test", "failed", Some("op-1")),
                None,
            ),
            check(
                "test-fail-invalid-category",
                11,
                "bad\ncategory",
                "failed",
                Some("op-2"),
            ),
            check("test-fail", 12, "test", "failed", Some("op-3")),
        ];
        let refs: Vec<&Observation> = rows.iter().collect();
        let reduction = reduce_decision_incidents(&refs, Some(ReadSnapshot::from(1)), true);
        assert_eq!(reduction.incidents.len(), 1);
        assert_eq!(reduction.unbound_signals.len(), 2);
        assert_eq!(reduction.coverage.unbound_signals_considered, 2);
        assert_eq!(reduction.coverage.state, CoverageState::Partial);
        assert!(reduction.coverage.page_truncated);
        assert!(reduction.coverage.has_reason(CoverageReason::EarlierObservationsOmitted));
        assert!(reduction.coverage.is_partial());
    }
}
