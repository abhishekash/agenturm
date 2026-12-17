//! Shared pure provider-neutral operation and reported-change reducer.
//!
//! This module is intentionally independent from provider parsers, storage,
//! application adapters and UI projection. It reduces admitted observations
//! into confirmed operation invocations and classified reported file-change
//! evidence keyed by exact source, session, worker, turn and operation
//! identity. Start and result facts pair only when every identity component
//! matches exactly; reused operation IDs split into proven start/result
//! cycles, unbound results remain unassigned, and reported file evidence is
//! never promoted to a verified disk mutation.
//!
//! Application and storage code can reuse the same reducer without importing
//! one another: the kernel remains the lowest shared contract crate.

use std::collections::BTreeMap;

use crate::work_summary::{
    ActionResult, ChangeEvidence, FactRef, ReportedChangeFact, SummaryValue, WorkActionKind,
};
use crate::{ExtensionId, Observation, ObservationKind, ObservationScope, ReadSnapshot};

/// Exact confirmed operation scope. Missing worker or turn identity stays
/// `None` and matches only another missing field, never a named worker/turn.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct OperationKey {
    pub source_id: ExtensionId,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: String,
}

impl OperationKey {
    /// Return the exact confirmed operation key for a session-scoped row, or
    /// `None` when session or operation identity is missing.
    pub fn from_observation(row: &Observation) -> Option<Self> {
        if row.identity.scope != ObservationScope::Session {
            return None;
        }
        let session_id = row
            .identity
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        let operation_id = row
            .identity
            .operation_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        Some(Self {
            source_id: row.harness_id.clone(),
            session_id: session_id.to_owned(),
            worker_id: row.identity.worker_id.clone(),
            turn_id: row.identity.turn_id.clone(),
            operation_id: operation_id.to_owned(),
        })
    }
}

/// One non-start result recorded inside a confirmed invocation cycle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationResultFact {
    pub result: ActionResult,
    pub fact: FactRef,
}

/// One confirmed operation invocation cycle. A cycle starts at an explicit
/// start fact and collects compatible results until another proven start.
/// A start-only invocation remains `Started` and never invents success.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationInvocation {
    pub key: OperationKey,
    pub kind: WorkActionKind,
    pub outcome: ActionResult,
    pub start: FactRef,
    pub finish: Option<FactRef>,
    pub results: Vec<OperationResultFact>,
    /// Every failed, interrupted or denied result fact, retained even when a
    /// later result in the same cycle succeeded.
    pub failures: Vec<FactRef>,
    /// Exact supporting facts for this cycle in recorded order.
    pub facts: Vec<FactRef>,
}

/// A result that could not be assigned to a confirmed invocation because its
/// exact identity was incomplete or no compatible start was proven.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnboundOperationResult {
    pub key: Option<OperationKey>,
    pub kind: WorkActionKind,
    pub result: ActionResult,
    pub fact: FactRef,
}

/// Pure reduction of one admitted evidence page into confirmed operations,
/// unassigned results and classified reported file-change evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationReduction {
    pub invocations: Vec<OperationInvocation>,
    pub unbound_results: Vec<UnboundOperationResult>,
    pub reported_changes: Vec<ReportedChangeFact>,
}

/// Map a recorded tool or MCP result string onto the shared action-result
/// vocabulary. Unrecognized values stay explicitly unknown.
pub fn parse_operation_result(raw: &str) -> ActionResult {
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

fn operation_kind(row: &Observation) -> Option<WorkActionKind> {
    match &row.kind {
        ObservationKind::Tool { category, .. } => Some(match category.as_str() {
            "shell" => WorkActionKind::Command,
            "file" => WorkActionKind::FileOperation,
            "mcp" => WorkActionKind::Mcp,
            _ => WorkActionKind::Tool,
        }),
        ObservationKind::McpCall { .. } => Some(WorkActionKind::Mcp),
        _ => None,
    }
}

fn raw_result(row: &Observation) -> Option<&str> {
    match &row.kind {
        ObservationKind::Tool { result, .. } | ObservationKind::McpCall { result, .. } => {
            Some(result.as_str())
        }
        _ => None,
    }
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
/// filtering, grouping or ordering, so a correction cannot resurrect a
/// superseded outcome or duplicate a reported change.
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

struct InvocationBuilder {
    key: OperationKey,
    kind: WorkActionKind,
    outcome: ActionResult,
    start: FactRef,
    finish: Option<FactRef>,
    results: Vec<OperationResultFact>,
    failures: Vec<FactRef>,
    facts: Vec<FactRef>,
}

impl InvocationBuilder {
    fn new(key: OperationKey, kind: WorkActionKind, start: &FactRef) -> Self {
        Self {
            key,
            kind,
            outcome: ActionResult::Started,
            start: start.clone(),
            finish: None,
            results: Vec::new(),
            failures: Vec::new(),
            facts: vec![start.clone()],
        }
    }

    fn push_result(&mut self, result: ActionResult, fact: FactRef) {
        if result.is_failure() {
            self.failures.push(fact.clone());
        }
        self.outcome = result;
        self.finish = Some(fact.clone());
        self.results.push(OperationResultFact {
            result,
            fact: fact.clone(),
        });
        self.facts.push(fact);
    }

    fn build(self) -> OperationInvocation {
        OperationInvocation {
            key: self.key,
            kind: self.kind,
            outcome: self.outcome,
            start: self.start,
            finish: self.finish,
            results: self.results,
            failures: self.failures,
            facts: self.facts,
        }
    }
}

fn reported_change_fact(
    row: &Observation,
    snapshot_id: Option<ReadSnapshot>,
) -> Option<ReportedChangeFact> {
    let fact = FactRef::from_observation(row, snapshot_id);
    match &row.kind {
        ObservationKind::FileEdit(edit) => Some(ReportedChangeFact {
            evidence: ChangeEvidence::ReportedEdit,
            added: SummaryValue::Known(u64::from(edit.added)),
            updated: SummaryValue::Known(u64::from(edit.updated)),
            deleted: SummaryValue::Known(u64::from(edit.deleted)),
            moved: SummaryValue::Known(u64::from(edit.moved)),
            files: SummaryValue::NotApplicable,
            fact,
        }),
        ObservationKind::FileChange(change) => Some(ReportedChangeFact {
            evidence: ChangeEvidence::ReportedTarget,
            added: SummaryValue::NotApplicable,
            updated: SummaryValue::NotApplicable,
            deleted: SummaryValue::NotApplicable,
            moved: SummaryValue::NotApplicable,
            files: SummaryValue::Known(u64::from(change.files)),
            fact,
        }),
        // A generic file tool row reports an attempted operation only. No
        // admitted observation proves a verified disk mutation.
        ObservationKind::Tool { category, .. } if category == "file" => Some(ReportedChangeFact {
            evidence: ChangeEvidence::AttemptedFileOperation,
            added: SummaryValue::Unknown,
            updated: SummaryValue::Unknown,
            deleted: SummaryValue::Unknown,
            moved: SummaryValue::Unknown,
            files: SummaryValue::Unknown,
            fact,
        }),
        _ => None,
    }
}

/// Reduce admitted observations into confirmed operation invocations,
/// unassigned results and classified reported file-change evidence.
pub fn reduce_operations(
    evidence: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
) -> OperationReduction {
    let rows = latest_rows(evidence);
    let mut reported_changes = Vec::new();
    let mut groups: BTreeMap<OperationKey, Vec<&Observation>> = BTreeMap::new();
    let mut unbound_results = Vec::new();
    let mut invocations = Vec::new();

    for &row in &rows {
        if let Some(change) = reported_change_fact(row, snapshot_id) {
            reported_changes.push(change);
        }
        let Some(kind) = operation_kind(row) else {
            continue;
        };
        let Some(raw) = raw_result(row) else {
            continue;
        };
        let result = parse_operation_result(raw);
        match OperationKey::from_observation(row) {
            Some(key) => groups.entry(key).or_default().push(row),
            None if result != ActionResult::Started => {
                unbound_results.push(UnboundOperationResult {
                    key: None,
                    kind,
                    result,
                    fact: FactRef::from_observation(row, snapshot_id),
                });
            }
            None => {}
        }
    }

    for (key, rows) in groups {
        let mut current: Option<InvocationBuilder> = None;
        for row in rows {
            let Some(kind) = operation_kind(row) else {
                continue;
            };
            let Some(raw) = raw_result(row) else {
                continue;
            };
            let result = parse_operation_result(raw);
            if result == ActionResult::Started {
                if let Some(builder) = current.take() {
                    invocations.push(builder.build());
                }
                current = Some(InvocationBuilder::new(
                    key.clone(),
                    kind,
                    &FactRef::from_observation(row, snapshot_id),
                ));
                continue;
            }
            let fact = FactRef::from_observation(row, snapshot_id);
            match current.as_mut() {
                Some(builder) if builder.kind == kind => builder.push_result(result, fact),
                _ => unbound_results.push(UnboundOperationResult {
                    key: Some(key.clone()),
                    kind,
                    result,
                    fact,
                }),
            }
        }
        if let Some(builder) = current {
            invocations.push(builder.build());
        }
    }

    invocations.sort_unstable_by(|left, right| {
        (
            left.start.observed_at_unix_ns,
            &left.key,
            left.start.event_id.as_str(),
            left.start.revision,
        )
            .cmp(&(
                right.start.observed_at_unix_ns,
                &right.key,
                right.start.event_id.as_str(),
                right.start.revision,
            ))
    });
    unbound_results.sort_unstable_by(|left, right| {
        (
            left.fact.observed_at_unix_ns,
            left.key.as_ref(),
            left.fact.event_id.as_str(),
            left.fact.revision,
        )
            .cmp(&(
                right.fact.observed_at_unix_ns,
                right.key.as_ref(),
                right.fact.event_id.as_str(),
                right.fact.revision,
            ))
    });

    OperationReduction {
        invocations,
        unbound_results,
        reported_changes,
    }
}

#[cfg(test)]
mod v2_e03_tests;
