//! Shared pure provider-neutral verification and outcome reducer.
//!
//! This module is intentionally independent from provider parsers, storage,
//! application adapters and UI projection. It reduces admitted observations
//! into exact source/session/worker/turn scopes with separate facts for the
//! recorded agent outcome, latest applicable checks, changes after checks,
//! failure evidence and pending human waits. Agent completion never implies
//! verification success: only an explicitly recorded passing check can, and a
//! passing check before a later compatible edit is stale for that edit.
//!
//! Checks are anchored by exact source/session/worker/turn/check identity and
//! ordered using revision-resolved recorded timestamps. Unavailable results,
//! missing ordering and assistant or unrelated tool output stay unknown rather
//! than becoming inferred passes. Pending waits resolve only through an exact
//! permission decision, an exact request closure or an authoritative terminal
//! lifecycle end for the same scope; unrelated tool success never clears one.
//!
//! Application and storage code can reuse the same reducer without importing
//! one another: the kernel remains the lowest shared contract crate.

use std::collections::{BTreeMap, BTreeSet};

use crate::native_review::{NativeRequestKind, NativeRequestState};
use crate::turn_lifecycle::{TurnKey, TurnOutcome, reduce_turn_lifecycles};
use crate::work_summary::{
    CheckFact, CheckResult, CoverageReason, CoverageState, FactRef, MAX_WORK_SUMMARY_CHECKS,
    MAX_WORK_SUMMARY_FACTS, OutcomeState, PendingRequestReason, SummaryValue, VerificationStatus,
};
use crate::{
    ExtensionId, Observation, ObservationKind, ObservationScope, ReadSnapshot, is_lifecycle_state,
};

/// Exact source/session/worker/turn scope for verification and outcome facts.
/// Missing worker or turn identity stays `None` and never matches a named
/// worker or turn.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct OutcomeScopeKey {
    pub source_id: ExtensionId,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
}

impl OutcomeScopeKey {
    /// Return the exact scope for a session-scoped observation, or `None` when
    /// the observation lacks a session identity.
    pub fn from_observation(row: &Observation) -> Option<Self> {
        if row.identity.scope != ObservationScope::Session {
            return None;
        }
        let session_id = row
            .identity
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        Some(Self {
            source_id: row.harness_id.clone(),
            session_id: session_id.to_owned(),
            worker_id: clean_optional_identity(row.identity.worker_id.as_deref()),
            turn_id: clean_optional_identity(row.identity.turn_id.as_deref()),
        })
    }

    pub fn from_turn_key(key: &TurnKey) -> Self {
        Self {
            source_id: key.source_id.clone(),
            session_id: key.session_id.clone(),
            worker_id: clean_optional_identity(key.worker_id.as_deref()),
            turn_id: Some(key.turn_id.clone()),
        }
    }

    pub fn turn_key(&self) -> Option<TurnKey> {
        Some(TurnKey {
            source_id: self.source_id.clone(),
            session_id: self.session_id.clone(),
            worker_id: self.worker_id.clone(),
            turn_id: self.turn_id.clone()?,
        })
    }
}

fn clean_optional_identity(value: Option<&str>) -> Option<String> {
    value.filter(|part| !part.is_empty()).map(str::to_owned)
}

/// Exact check anchor: source/session/worker/turn plus the recorded check
/// category. Different check categories never overwrite one another.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct CheckScopeKey {
    pub scope: OutcomeScopeKey,
    pub check: String,
}

/// Latest applicable result for one exact check anchor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LatestCheckResult {
    pub key: CheckScopeKey,
    pub result: CheckResult,
    pub fact: FactRef,
    /// Compatible changes in the same exact outcome scope recorded strictly
    /// after this check with explicit known time ordering.
    pub changes_after: Vec<FactRef>,
    /// A passing check is stale when a later compatible change exists.
    pub stale: bool,
    /// A passing check cannot prove coverage of a compatible change whose
    /// recorded time is missing on either side.
    pub ordering_unknown: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ChangeKind {
    ReportedEdit,
    ReportedTarget,
}

/// One exact check/change ordering pair in the same outcome scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeAfterCheck {
    pub check: CheckScopeKey,
    pub check_fact: FactRef,
    pub check_result: CheckResult,
    pub change: FactRef,
    pub change_kind: ChangeKind,
    /// True when the earlier check passed and the later change invalidates it.
    pub stale: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum FailureKind {
    TurnFailed,
    TurnInterrupted,
    CheckFailed,
    DiagnosticError,
}

/// Explicit failure evidence kept separate from agent completion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FailureFact {
    pub kind: FailureKind,
    pub fact: FactRef,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum WaitResolutionKind {
    PermissionDecision,
    RequestClosed,
    AuthoritativeTurnEnd,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitResolution {
    pub kind: WaitResolutionKind,
    pub fact: FactRef,
}

/// One typed pending wait with explicit resolution evidence when resolved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingRequestOutcome {
    pub owner: OutcomeScopeKey,
    pub request_id: String,
    pub kind: NativeRequestKind,
    pub reason: PendingRequestReason,
    pub fact: FactRef,
    pub resolution: Option<WaitResolution>,
}

impl PendingRequestOutcome {
    pub fn is_pending(&self) -> bool {
        self.resolution.is_none()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerificationOutcomeCoverage {
    pub state: CoverageState,
    pub page_truncated: bool,
    pub checks_truncated: bool,
    pub failures_truncated: bool,
    pub pending_requests_truncated: bool,
    pub changes_after_checks_truncated: bool,
    pub evidence_refs_truncated: bool,
    pub reasons: Vec<CoverageReason>,
}

impl VerificationOutcomeCoverage {
    pub fn is_partial(&self) -> bool {
        self.state == CoverageState::Partial
    }

    pub fn has_reason(&self, reason: CoverageReason) -> bool {
        self.reasons.contains(&reason)
    }
}

/// Actionable typed verification/outcome summary for one exact scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopedVerificationOutcome {
    pub scope: OutcomeScopeKey,
    /// Latest confirmed turn outcome for this scope, separate from checks.
    pub outcome: Option<TurnOutcome>,
    pub verification_status: VerificationStatus,
    pub latest_checks: Vec<LatestCheckResult>,
    /// Latest revisions of visible check facts in recorded order, bounded to
    /// the last [`MAX_WORK_SUMMARY_CHECKS`] entries.
    pub checks: Vec<CheckFact>,
    pub checks_total: SummaryValue<u64>,
    pub failed_checks: SummaryValue<u64>,
    pub checks_truncated: bool,
    pub changes_after_checks: Vec<ChangeAfterCheck>,
    pub failures: Vec<FailureFact>,
    pub pending_requests: Vec<PendingRequestOutcome>,
    pub evidence_refs: Vec<FactRef>,
    pub coverage: VerificationOutcomeCoverage,
    pub first_observed_at_unix_ns: u64,
    pub last_observed_at_unix_ns: u64,
}

/// Whole-page reduction of verification, outcome, failure and wait facts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerificationOutcomeReduction {
    pub snapshot_id: Option<ReadSnapshot>,
    pub page_truncated: bool,
    pub scopes: Vec<ScopedVerificationOutcome>,
    /// Check facts that could not be anchored to an exact check scope
    /// (missing session scope or check category).
    pub unbound_checks: Vec<FactRef>,
}

impl VerificationOutcomeReduction {
    pub fn scope(&self, scope: &OutcomeScopeKey) -> Option<&ScopedVerificationOutcome> {
        self.scopes.iter().find(|entry| &entry.scope == scope)
    }
}

/// Map a recorded check result string onto the closed check vocabulary.
/// Anything other than an explicit pass or failure stays unknown.
pub fn parse_check_result(raw: &str) -> CheckResult {
    match raw {
        "passed" => CheckResult::Passed,
        "failed" => CheckResult::Failed,
        _ => CheckResult::Unknown,
    }
}

#[derive(Clone)]
struct CheckRow {
    category: String,
    result: CheckResult,
    fact: FactRef,
    observed_at: u64,
}

#[derive(Clone)]
struct ChangeRow {
    kind: ChangeKind,
    fact: FactRef,
    observed_at: u64,
}

fn observation_order(row: &Observation) -> (u64, &str, &str, u32) {
    (
        row.observed_at_unix_ns,
        row.harness_id.as_str(),
        row.event_id.as_str(),
        row.revision,
    )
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
    let mut rows: Vec<&'a Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|&row| observation_order(row));
    rows
}

fn is_session_scoped(row: &Observation) -> bool {
    row.identity.scope == ObservationScope::Session
        && row
            .identity
            .session_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
}

fn valid_check_category(category: &str) -> bool {
    !category.is_empty() && !category.chars().any(char::is_control)
}

fn is_relevant_kind(row: &Observation) -> bool {
    match &row.kind {
        ObservationKind::Lifecycle { state, .. } => is_lifecycle_state(state),
        ObservationKind::Check { category, .. } => valid_check_category(category),
        ObservationKind::FileEdit(_) | ObservationKind::FileChange(_) => true,
        ObservationKind::Diagnostic { severity, .. } => severity == "error",
        ObservationKind::NativeRequest(_) | ObservationKind::PermissionDecision(_) => true,
        _ => false,
    }
}

fn is_scope_anchor_kind(row: &Observation) -> bool {
    match &row.kind {
        ObservationKind::Lifecycle { state, .. } => is_lifecycle_state(state),
        ObservationKind::Check { .. } => true,
        ObservationKind::FileEdit(_) | ObservationKind::FileChange(_) => true,
        ObservationKind::Diagnostic { severity, .. } => severity == "error",
        ObservationKind::NativeRequest(_) => true,
        // A decision only resolves waits in a scope anchored by another fact.
        ObservationKind::PermissionDecision(_) => false,
        _ => false,
    }
}

fn take_last<T>(mut items: Vec<T>, max: usize) -> (Vec<T>, bool) {
    if items.len() <= max {
        return (items, false);
    }
    (items.split_off(items.len() - max), true)
}

/// Reduce admitted observations into exact-scoped verification/outcome
/// summaries. The newest visible revision of each source event wins before
/// scope filtering and ordering.
pub fn reduce_verification_outcomes(
    evidence: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> VerificationOutcomeReduction {
    let rows = latest_rows(evidence);
    let session_rows: Vec<&Observation> = rows
        .iter()
        .copied()
        .filter(|row| is_session_scoped(row))
        .collect();
    let turns = reduce_turn_lifecycles(&session_rows, snapshot_id, page_truncated);
    let mut turn_outcomes: BTreeMap<OutcomeScopeKey, TurnOutcome> = turns
        .into_iter()
        .map(|turn| (OutcomeScopeKey::from_turn_key(&turn.key), turn.outcome))
        .collect();

    let mut anchored_scopes = BTreeSet::new();
    let mut unbound_checks = Vec::new();
    for &row in &rows {
        if let ObservationKind::Check { category, .. } = &row.kind
            && (!is_session_scoped(row) || !valid_check_category(category))
        {
            unbound_checks.push(FactRef::from_observation(row, snapshot_id));
            continue;
        }
        if !is_session_scoped(row) || !is_scope_anchor_kind(row) {
            continue;
        }
        if let Some(scope) = OutcomeScopeKey::from_observation(row) {
            anchored_scopes.insert(scope);
        }
    }
    let mut scope_rows: BTreeMap<OutcomeScopeKey, Vec<&Observation>> = anchored_scopes
        .into_iter()
        .map(|scope| (scope, Vec::new()))
        .collect();
    for &row in &rows {
        if !is_session_scoped(row) || !is_relevant_kind(row) {
            continue;
        }
        let Some(scope) = OutcomeScopeKey::from_observation(row) else {
            continue;
        };
        if let Some(list) = scope_rows.get_mut(&scope) {
            list.push(row);
        }
    }

    let mut scopes = Vec::with_capacity(scope_rows.len());
    for (scope, scoped_rows) in scope_rows {
        let confirmed_outcome = turn_outcomes.remove(&scope);
        scopes.push(reduce_scope(
            scope,
            &scoped_rows,
            confirmed_outcome,
            snapshot_id,
            page_truncated,
        ));
    }

    VerificationOutcomeReduction {
        snapshot_id,
        page_truncated,
        scopes,
        unbound_checks,
    }
}

fn push_fact(refs: &mut Vec<FactRef>, truncated: &mut bool, fact: &FactRef) {
    if refs.iter().any(|existing| existing == fact) {
        return;
    }
    if refs.len() == MAX_WORK_SUMMARY_FACTS {
        *truncated = true;
        return;
    }
    refs.push(fact.clone());
}

fn reduce_scope(
    scope: OutcomeScopeKey,
    rows: &[&Observation],
    confirmed_outcome: Option<TurnOutcome>,
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> ScopedVerificationOutcome {
    let first_observed_at_unix_ns = rows.first().map_or(0, |row| row.observed_at_unix_ns);
    let last_observed_at_unix_ns = rows.last().map_or(0, |row| row.observed_at_unix_ns);
    let mut raw_outcome: Option<TurnOutcome> = None;
    let mut check_rows: Vec<CheckRow> = Vec::new();
    let mut changes: Vec<ChangeRow> = Vec::new();
    let mut failures: Vec<FailureFact> = Vec::new();
    let mut pending_requests: Vec<PendingRequestOutcome> = Vec::new();
    let mut active_waits: BTreeMap<String, usize> = BTreeMap::new();

    for &row in rows {
        let fact = FactRef::from_observation(row, snapshot_id);
        let observed_at = row.observed_at_unix_ns;
        match &row.kind {
            ObservationKind::Lifecycle { state, reason_code } if is_lifecycle_state(state) => {
                raw_outcome = Some(TurnOutcome {
                    state: OutcomeState::from_recorded_state(state),
                    recorded_state: state.clone(),
                    reason_code: reason_code.clone(),
                    fact: fact.clone(),
                });
                if state == "failed" {
                    failures.push(FailureFact {
                        kind: FailureKind::TurnFailed,
                        fact: fact.clone(),
                    });
                } else if state == "interrupted" {
                    failures.push(FailureFact {
                        kind: FailureKind::TurnInterrupted,
                        fact: fact.clone(),
                    });
                }
                if matches!(state.as_str(), "completed" | "failed" | "interrupted") {
                    for (_, index) in std::mem::take(&mut active_waits) {
                        if pending_requests[index].resolution.is_none() {
                            pending_requests[index].resolution = Some(WaitResolution {
                                kind: WaitResolutionKind::AuthoritativeTurnEnd,
                                fact: fact.clone(),
                            });
                        }
                    }
                }
            }
            ObservationKind::Check { category, result } => {
                let result = parse_check_result(result);
                if result == CheckResult::Failed {
                    failures.push(FailureFact {
                        kind: FailureKind::CheckFailed,
                        fact: fact.clone(),
                    });
                }
                check_rows.push(CheckRow {
                    category: category.clone(),
                    result,
                    fact,
                    observed_at,
                });
            }
            ObservationKind::FileEdit(_) => changes.push(ChangeRow {
                kind: ChangeKind::ReportedEdit,
                fact,
                observed_at,
            }),
            ObservationKind::FileChange(_) => changes.push(ChangeRow {
                kind: ChangeKind::ReportedTarget,
                fact,
                observed_at,
            }),
            ObservationKind::Diagnostic { .. } => failures.push(FailureFact {
                kind: FailureKind::DiagnosticError,
                fact,
            }),
            ObservationKind::NativeRequest(request) => match request.state {
                NativeRequestState::Requested => {
                    let reason = match request.request_kind {
                        NativeRequestKind::Approval => PendingRequestReason::Approval,
                        NativeRequestKind::UserInput => PendingRequestReason::UserInput,
                    };
                    let outcome = PendingRequestOutcome {
                        owner: scope.clone(),
                        request_id: request.request_id.clone(),
                        kind: request.request_kind,
                        reason,
                        fact,
                        resolution: None,
                    };
                    let index = if let Some(existing) = active_waits.remove(&request.request_id) {
                        pending_requests[existing] = outcome;
                        existing
                    } else {
                        let index = pending_requests.len();
                        pending_requests.push(outcome);
                        index
                    };
                    active_waits.insert(request.request_id.clone(), index);
                }
                NativeRequestState::Closed => {
                    if let Some(index) = active_waits.get(&request.request_id).copied()
                        && pending_requests[index].kind == request.request_kind
                    {
                        active_waits.remove(&request.request_id);
                        if pending_requests[index].resolution.is_none() {
                            pending_requests[index].resolution = Some(WaitResolution {
                                kind: WaitResolutionKind::RequestClosed,
                                fact,
                            });
                        }
                    }
                }
            },
            ObservationKind::PermissionDecision(decision) => {
                if let Some(request_id) = decision.request_id.as_deref()
                    && let Some(index) = active_waits.remove(request_id)
                    && pending_requests[index].resolution.is_none()
                {
                    pending_requests[index].resolution = Some(WaitResolution {
                        kind: WaitResolutionKind::PermissionDecision,
                        fact,
                    });
                }
            }
            _ => {}
        }
    }

    let outcome = confirmed_outcome.or(raw_outcome);
    let mut latest_by_check: BTreeMap<String, CheckRow> = BTreeMap::new();
    for check in &check_rows {
        latest_by_check.insert(check.category.clone(), check.clone());
    }
    let mut latest_checks: Vec<LatestCheckResult> = Vec::new();
    let mut changes_after_checks: Vec<ChangeAfterCheck> = Vec::new();
    for (category, latest) in &latest_by_check {
        let mut changes_after = Vec::new();
        let mut ordering_unknown = false;
        for change in &changes {
            match (latest.observed_at, change.observed_at) {
                (0, _) | (_, 0) => {
                    if latest.result == CheckResult::Passed {
                        ordering_unknown = true;
                    }
                }
                (check_at, change_at) if change_at > check_at => {
                    changes_after.push(change.fact.clone());
                    changes_after_checks.push(ChangeAfterCheck {
                        check: CheckScopeKey {
                            scope: scope.clone(),
                            check: category.clone(),
                        },
                        check_fact: latest.fact.clone(),
                        check_result: latest.result,
                        change: change.fact.clone(),
                        change_kind: change.kind,
                        stale: latest.result == CheckResult::Passed,
                    });
                }
                _ => {}
            }
        }
        let stale = latest.result == CheckResult::Passed && !changes_after.is_empty();
        latest_checks.push(LatestCheckResult {
            key: CheckScopeKey {
                scope: scope.clone(),
                check: category.clone(),
            },
            result: latest.result,
            fact: latest.fact.clone(),
            changes_after,
            stale,
            ordering_unknown,
        });
    }

    let mut any_failed = false;
    let mut any_stale = false;
    let mut any_unknown = false;
    let mut any_passed = false;
    for check in &latest_checks {
        match check.result {
            CheckResult::Failed => any_failed = true,
            CheckResult::Unknown => any_unknown = true,
            CheckResult::Passed if check.stale => any_stale = true,
            CheckResult::Passed if check.ordering_unknown => any_unknown = true,
            CheckResult::Passed => any_passed = true,
        }
    }
    let verification_status = if any_failed {
        VerificationStatus::Failed
    } else if any_stale {
        VerificationStatus::Stale
    } else if any_unknown {
        VerificationStatus::Unknown
    } else if any_passed {
        VerificationStatus::Passed
    } else {
        VerificationStatus::Unknown
    };

    let total_checks = check_rows.len();
    let failed_check_count = check_rows
        .iter()
        .filter(|check| check.result == CheckResult::Failed)
        .count();
    let (checks_total, failed_checks) = if page_truncated || total_checks == 0 {
        (SummaryValue::Unknown, SummaryValue::Unknown)
    } else {
        (
            SummaryValue::Known(total_checks as u64),
            SummaryValue::Known(failed_check_count as u64),
        )
    };
    let check_facts: Vec<CheckFact> = check_rows
        .iter()
        .map(|check| CheckFact {
            category: check.category.clone(),
            result: check.result,
            fact: check.fact.clone(),
        })
        .collect();
    let (checks, mut checks_truncated) = take_last(check_facts, MAX_WORK_SUMMARY_CHECKS);
    let (latest_checks, latest_truncated) = take_last(latest_checks, MAX_WORK_SUMMARY_CHECKS);
    checks_truncated |= latest_truncated;
    let (changes_after_checks, changes_after_checks_truncated) =
        take_last(changes_after_checks, MAX_WORK_SUMMARY_FACTS);
    let (failures, failures_truncated) = take_last(failures, MAX_WORK_SUMMARY_FACTS);
    let (pending_requests, pending_requests_truncated) =
        take_last(pending_requests, MAX_WORK_SUMMARY_CHECKS);

    let mut evidence_refs = Vec::new();
    let mut evidence_refs_truncated = false;
    if let Some(outcome) = &outcome {
        push_fact(
            &mut evidence_refs,
            &mut evidence_refs_truncated,
            &outcome.fact,
        );
    }
    for latest in &latest_checks {
        push_fact(
            &mut evidence_refs,
            &mut evidence_refs_truncated,
            &latest.fact,
        );
        for change in &latest.changes_after {
            push_fact(&mut evidence_refs, &mut evidence_refs_truncated, change);
        }
    }
    for paired in &changes_after_checks {
        push_fact(
            &mut evidence_refs,
            &mut evidence_refs_truncated,
            &paired.check_fact,
        );
        push_fact(
            &mut evidence_refs,
            &mut evidence_refs_truncated,
            &paired.change,
        );
    }
    for check in &checks {
        push_fact(
            &mut evidence_refs,
            &mut evidence_refs_truncated,
            &check.fact,
        );
    }
    for change in &changes {
        push_fact(
            &mut evidence_refs,
            &mut evidence_refs_truncated,
            &change.fact,
        );
    }
    for failure in &failures {
        push_fact(
            &mut evidence_refs,
            &mut evidence_refs_truncated,
            &failure.fact,
        );
    }
    for wait in &pending_requests {
        push_fact(&mut evidence_refs, &mut evidence_refs_truncated, &wait.fact);
        if let Some(resolution) = &wait.resolution {
            push_fact(
                &mut evidence_refs,
                &mut evidence_refs_truncated,
                &resolution.fact,
            );
        }
    }

    let collection_truncated = checks_truncated
        || failures_truncated
        || pending_requests_truncated
        || changes_after_checks_truncated
        || evidence_refs_truncated;
    let mut reasons = Vec::new();
    if page_truncated {
        reasons.push(CoverageReason::EarlierObservationsOmitted);
    }
    if collection_truncated {
        reasons.push(CoverageReason::CollectionLimitReached);
    }
    let state = if page_truncated || collection_truncated {
        CoverageState::Partial
    } else {
        CoverageState::Complete
    };
    let coverage = VerificationOutcomeCoverage {
        state,
        page_truncated,
        checks_truncated,
        failures_truncated,
        pending_requests_truncated,
        changes_after_checks_truncated,
        evidence_refs_truncated,
        reasons,
    };

    ScopedVerificationOutcome {
        scope,
        outcome,
        verification_status,
        latest_checks,
        checks,
        checks_total,
        failed_checks,
        checks_truncated,
        changes_after_checks,
        failures,
        pending_requests,
        evidence_refs,
        coverage,
        first_observed_at_unix_ns,
        last_observed_at_unix_ns,
    }
}

#[cfg(test)]
mod v2_e04_tests;
