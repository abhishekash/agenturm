//! Provider-neutral observed outcome projection from admitted observations.
//!
//! Produces display-safe change, verification, Git and failure facts for the
//! shared [`agenturm_ui::outcome::ObservedOutcome`] contract. The projection
//! reads only admitted `Observation` values in one exact source/session/
//! worker/turn scope. It never reads the ambient working tree, never parses
//! provider names, command text, paths, output or assistant prose, and never
//! promotes an attempted or reported action to a verified result.
//!
//! - Typed file edit/change reports keep their reported counts distinct from
//!   any verified mutation. A generic file tool operation remains an attempt
//!   and never becomes a file count.
//! - Checks come only from explicit `Check` observations. Missing checks are
//!   not a failure, and completion never implies verification.
//! - Git facts come only from typed pull-request and commit artifact
//!   observations; producer-declared claims stay qualified as reported and an
//!   observed workspace head is not an agent edit.
//! - Failure evidence contains explicit failed/denied/interrupted operations,
//!   latest failed checks, error diagnostics and failed/interrupted turn
//!   lifecycles. Earlier failures superseded by a passing retry are not
//!   current failures.
//!
//! Exact `FactRef` identity (including revision, operation and snapshot) is
//! retained on each typed fact before display strings are derived.

use std::collections::{BTreeMap, BTreeSet};

use agenturm_kernel::operation_lifecycle::{
    OperationInvocation, UnboundOperationResult, parse_operation_result, reduce_operations,
};
use agenturm_kernel::verification_outcome::parse_check_result;
use agenturm_kernel::work_summary::{ActionResult, CheckResult, FactRef, WorkActionKind};
use agenturm_kernel::{
    Observation, ObservationKind, ObservationScope, ReadSnapshot, is_valid_tool_operation,
};
use agenturm_protocol::observation::{
    ArtifactRevisionLink, ArtifactRevisionOrigin, ArtifactRevisionValue,
};
use agenturm_ui::outcome::ObservedOutcome;

const MAX_DISPLAY_BYTES: usize = 160;

/// Exact admission scope for one observed outcome projection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OutcomeScope {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    /// When present, only observations for this exact turn are considered.
    /// When absent, observations from any turn in the exact worker scope are
    /// considered, which is used only when no turn identity was recorded.
    pub turn_id: Option<String>,
}

impl OutcomeScope {
    pub(crate) fn new(source_id: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            session_id: session_id.into(),
            worker_id: None,
            turn_id: None,
        }
    }

    pub(crate) fn worker(mut self, worker_id: Option<&str>) -> Self {
        self.worker_id = worker_id.map(str::to_owned);
        self
    }

    pub(crate) fn turn(mut self, turn_id: Option<&str>) -> Self {
        self.turn_id = turn_id.map(str::to_owned);
        self
    }
}

/// Typed observed facts for one exact scope, with display-safe strings
/// derived by [`ObservedOutcomeProjection::observed`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ObservedOutcomeProjection {
    pub changes: Vec<ChangeFact>,
    pub checks: Vec<CheckFact>,
    pub git: Vec<GitFact>,
    pub failures: Vec<FailureFact>,
}

/// One typed file-change fact. Reported and verified counts remain distinct.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ChangeFact {
    pub kind: ChangeFactKind,
    pub fact: FactRef,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ChangeFactKind {
    /// Source-reported edit counts; never verified disk state.
    ReportedEdit {
        added: u64,
        updated: u64,
        deleted: u64,
        moved: u64,
    },
    /// Source-reported target count for a patch record.
    ReportedTarget { files: u64 },
    /// Reserved for an explicitly verified mutation; no observation kind
    /// promotes reported edit evidence into this variant.
    #[allow(dead_code)] // No current observation kind proves an agent file mutation.
    VerifiedMutation { files: u64 },
    /// A generic file operation attempt with no typed edit evidence.
    AttemptedFileOperation {
        operation: Option<String>,
        result: ActionResult,
    },
}

/// One latest applicable verification outcome for a check category.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CheckFact {
    /// Display-safe label, e.g. `cargo test` or `tests`.
    pub label: String,
    /// Sanitized recorded check category (`test`, `lint`, `build` or other).
    pub category: String,
    pub result: CheckResult,
    pub stale: bool,
    pub ordering_unknown: bool,
    pub fact: FactRef,
}

/// One typed Git fact from an admitted pull-request or commit observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GitFact {
    pub kind: GitFactKind,
    /// Exact producer-declared link carried by a commit artifact, when present.
    pub linked_fact: Option<ArtifactRevisionLink>,
    pub fact: FactRef,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GitFactKind {
    PullRequest {
        repository: String,
        number: u64,
    },
    CommitArtifact {
        revision: ArtifactRevisionValue,
        origin: ArtifactRevisionOrigin,
    },
}

/// One actionable failure fact.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FailureFact {
    pub kind: FailureFactKind,
    pub fact: FactRef,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FailureFactKind {
    CheckFailed { label: String },
    OperationFailed { label: String, result: ActionResult },
    DiagnosticError,
    TurnFailed,
    TurnInterrupted,
}

impl ObservedOutcomeProjection {
    #[allow(dead_code)]
    pub(crate) fn is_empty(&self) -> bool {
        self.changes.is_empty()
            && self.checks.is_empty()
            && self.git.is_empty()
            && self.failures.is_empty()
    }

    /// Exact facts cited by this projection, in deterministic category order.
    #[allow(dead_code)]
    pub(crate) fn evidence_refs(&self) -> Vec<FactRef> {
        let mut refs = Vec::new();
        let mut push = |fact: &FactRef| {
            if !refs.contains(fact) {
                refs.push(fact.clone());
            }
        };
        for fact in &self.changes {
            push(&fact.fact);
        }
        for fact in &self.checks {
            push(&fact.fact);
        }
        for fact in &self.git {
            push(&fact.fact);
        }
        for fact in &self.failures {
            push(&fact.fact);
        }
        refs
    }

    /// Derive the display-safe shared outcome for Agents, Review and Activity.
    pub(crate) fn observed(&self) -> ObservedOutcome {
        let mut changes = Vec::new();
        let mut reported_files = 0_u64;
        let mut verified_files = 0_u64;
        for fact in &self.changes {
            match &fact.kind {
                ChangeFactKind::ReportedEdit {
                    added,
                    updated,
                    deleted,
                    moved,
                } => {
                    reported_files += added + updated + deleted + moved;
                }
                ChangeFactKind::ReportedTarget { files } => {
                    reported_files += files;
                }
                ChangeFactKind::VerifiedMutation { files } => {
                    verified_files += files;
                }
                ChangeFactKind::AttemptedFileOperation { .. } => {}
            }
        }
        if verified_files > 0 {
            changes.push(file_count_line(verified_files, "verified"));
        }
        if reported_files > 0 {
            changes.push(file_count_line(reported_files, "reported"));
        }
        for fact in &self.changes {
            if let Some(text) = fact.attempt_text() {
                push_unique(&mut changes, text);
            }
        }

        let checks = self
            .checks
            .iter()
            .map(CheckFact::text)
            .filter(|text| !text.is_empty())
            .collect();

        let mut git = Vec::new();
        for fact in &self.git {
            push_unique(&mut git, fact.text());
        }

        let mut failures = Vec::new();
        for fact in &self.failures {
            push_unique(&mut failures, fact.text());
        }

        ObservedOutcome {
            changes,
            checks,
            git,
            failures,
        }
    }
}

impl ChangeFact {
    fn attempt_text(&self) -> Option<String> {
        let ChangeFactKind::AttemptedFileOperation { operation, result } = &self.kind else {
            return None;
        };
        let operation = operation.as_deref().filter(|value| !value.is_empty());
        // A read is not an attempted file change.
        if operation.is_some_and(|value| value.eq_ignore_ascii_case("read")) {
            return None;
        }
        let subject = operation.unwrap_or("File operation");
        let outcome = match result {
            ActionResult::Started => "started · not a confirmed change",
            ActionResult::Succeeded | ActionResult::Completed | ActionResult::Passed => {
                "completed · change not confirmed"
            }
            ActionResult::Failed | ActionResult::Interrupted | ActionResult::Denied => return None,
            ActionResult::Unknown => "outcome unknown · change not confirmed",
            ActionResult::Recorded => "recorded · change not confirmed",
        };
        Some(format!("{subject} {outcome}"))
    }
}

impl CheckFact {
    pub(crate) fn text(&self) -> String {
        let result = match self.result {
            CheckResult::Passed => "passed",
            CheckResult::Failed => "failed",
            CheckResult::Unknown => "result unknown",
        };
        let base = format!("{} {result}", self.label);
        if self.result != CheckResult::Passed {
            base
        } else if self.stale {
            format!("{base} · stale after later change")
        } else if self.ordering_unknown {
            format!("{base} · ordering with later change unknown")
        } else {
            base
        }
    }
}

impl GitFact {
    pub(crate) fn text(&self) -> String {
        match &self.kind {
            GitFactKind::PullRequest { repository, number } => {
                let repository = clean_display_text(repository);
                if repository.is_empty() {
                    format!("Pull request #{number}")
                } else {
                    format!("Pull request #{number} · {repository}")
                }
            }
            GitFactKind::CommitArtifact { revision, origin } => commit_text(revision, *origin),
        }
    }
}

impl FailureFact {
    pub(crate) fn text(&self) -> String {
        match &self.kind {
            FailureFactKind::CheckFailed { label } => format!("{label} failed"),
            FailureFactKind::OperationFailed { label, result } => {
                let verb = match result {
                    ActionResult::Interrupted => "interrupted",
                    ActionResult::Denied => "denied",
                    ActionResult::Failed => "failed",
                    _ => "failed",
                };
                format!("{label} {verb}")
            }
            FailureFactKind::DiagnosticError => "Reported error".into(),
            FailureFactKind::TurnFailed => "Turn failed".into(),
            FailureFactKind::TurnInterrupted => "Turn interrupted".into(),
        }
    }
}

/// Project one exact scope's admitted observations into typed observed facts.
/// Corrections use the newest revision of each source event; observations
/// from another source, session, worker or turn never cross into this scope.
pub(crate) fn project(
    evidence: &[Observation],
    scope: &OutcomeScope,
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> ObservedOutcomeProjection {
    let rows = scoped_latest_rows(evidence, scope);
    if rows.is_empty() {
        return ObservedOutcomeProjection::default();
    }

    let mut changes = Vec::new();
    let mut checks = Vec::new();
    let mut git = Vec::new();
    let mut failures = Vec::new();
    let mut typed_operations = BTreeSet::new();

    for &row in &rows {
        match &row.kind {
            ObservationKind::FileEdit(edit) => {
                if let Some(key) = scoped_operation_key(row) {
                    typed_operations.insert(key);
                }
                changes.push(ChangeFact {
                    kind: ChangeFactKind::ReportedEdit {
                        added: u64::from(edit.added),
                        updated: u64::from(edit.updated),
                        deleted: u64::from(edit.deleted),
                        moved: u64::from(edit.moved),
                    },
                    fact: FactRef::from_observation(row, snapshot_id),
                });
            }
            ObservationKind::FileChange(change) => {
                if let Some(key) = scoped_operation_key(row) {
                    typed_operations.insert(key);
                }
                changes.push(ChangeFact {
                    kind: ChangeFactKind::ReportedTarget {
                        files: u64::from(change.files),
                    },
                    fact: FactRef::from_observation(row, snapshot_id),
                });
            }
            _ => {}
        }
    }

    let operations = reduce_operations(&rows, snapshot_id);
    let mut covered_events = BTreeSet::new();
    for invocation in &operations.invocations {
        for fact in &invocation.facts {
            covered_events.insert((fact.event_id.clone(), fact.revision));
        }
        project_invocation(
            invocation,
            &rows,
            &typed_operations,
            &mut changes,
            &mut failures,
        );
    }
    for unbound in &operations.unbound_results {
        covered_events.insert((unbound.fact.event_id.clone(), unbound.fact.revision));
        project_unbound(
            unbound,
            &rows,
            &typed_operations,
            &mut changes,
            &mut failures,
        );
    }
    project_standalone_operations(
        &rows,
        &covered_events,
        snapshot_id,
        &mut changes,
        &mut failures,
    );
    project_diagnostics_and_lifecycle(&rows, snapshot_id, &mut failures);
    project_checks(
        &rows,
        snapshot_id,
        page_truncated,
        &mut checks,
        &mut failures,
    );
    project_git(&rows, snapshot_id, &mut git);

    failures.sort_by(|left, right| {
        let left_at = left.fact.observed_at_unix_ns.unwrap_or(0);
        let right_at = right.fact.observed_at_unix_ns.unwrap_or(0);
        (
            left_at,
            left.fact.event_id.as_str(),
            left.fact.revision,
            left.fact.source_id.as_str(),
        )
            .cmp(&(
                right_at,
                right.fact.event_id.as_str(),
                right.fact.revision,
                right.fact.source_id.as_str(),
            ))
    });

    ObservedOutcomeProjection {
        changes,
        checks,
        git,
        failures,
    }
}

fn scoped_latest_rows<'a>(
    evidence: &'a [Observation],
    scope: &OutcomeScope,
) -> Vec<&'a Observation> {
    let mut latest: BTreeMap<(&str, &str), &'a Observation> = BTreeMap::new();
    for row in evidence {
        if row.identity.scope != ObservationScope::Session
            || row.harness_id.as_str() != scope.source_id
            || row.identity.session_id.as_deref() != Some(scope.session_id.as_str())
            || row.identity.worker_id != scope.worker_id
            || scope
                .turn_id
                .as_deref()
                .is_some_and(|turn| row.identity.turn_id.as_deref() != Some(turn))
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

fn scoped_operation_key(row: &Observation) -> Option<(Option<String>, String)> {
    let operation = row
        .identity
        .operation_id
        .as_deref()
        .filter(|operation| !operation.is_empty())?;
    Some((row.identity.turn_id.clone(), operation.to_owned()))
}

fn project_invocation(
    invocation: &OperationInvocation,
    rows: &[&Observation],
    typed_operations: &BTreeSet<(Option<String>, String)>,
    changes: &mut Vec<ChangeFact>,
    failures: &mut Vec<FailureFact>,
) {
    let paired = typed_operations.contains(&(
        invocation.key.turn_id.clone(),
        invocation.key.operation_id.clone(),
    ));
    match invocation.kind {
        WorkActionKind::FileOperation => {
            if is_failure_result(invocation.outcome) {
                let fact = invocation
                    .finish
                    .clone()
                    .or_else(|| invocation.failures.last().cloned())
                    .unwrap_or_else(|| invocation.start.clone());
                let label =
                    operation_label(invocation.kind, &invocation.facts, rows, invocation.outcome);
                failures.push(FailureFact {
                    kind: FailureFactKind::OperationFailed {
                        label,
                        result: invocation.outcome,
                    },
                    fact,
                });
            } else if !paired {
                let fact = invocation
                    .finish
                    .clone()
                    .unwrap_or_else(|| invocation.start.clone());
                let operation = permitted_operation(&invocation.facts, rows, invocation.outcome);
                changes.push(ChangeFact {
                    kind: ChangeFactKind::AttemptedFileOperation {
                        operation,
                        result: invocation.outcome,
                    },
                    fact,
                });
            }
        }
        WorkActionKind::Command | WorkActionKind::Mcp | WorkActionKind::Tool => {
            if is_failure_result(invocation.outcome) {
                let fact = invocation
                    .finish
                    .clone()
                    .or_else(|| invocation.failures.last().cloned())
                    .unwrap_or_else(|| invocation.start.clone());
                let label =
                    operation_label(invocation.kind, &invocation.facts, rows, invocation.outcome);
                failures.push(FailureFact {
                    kind: FailureFactKind::OperationFailed {
                        label,
                        result: invocation.outcome,
                    },
                    fact,
                });
            }
        }
        _ => {}
    }
}

fn project_unbound(
    unbound: &UnboundOperationResult,
    rows: &[&Observation],
    typed_operations: &BTreeSet<(Option<String>, String)>,
    changes: &mut Vec<ChangeFact>,
    failures: &mut Vec<FailureFact>,
) {
    let paired = unbound.key.as_ref().is_some_and(|key| {
        typed_operations.contains(&(key.turn_id.clone(), key.operation_id.clone()))
    });
    match unbound.kind {
        WorkActionKind::FileOperation => {
            if is_failure_result(unbound.result) {
                let label = operation_label(
                    unbound.kind,
                    std::slice::from_ref(&unbound.fact),
                    rows,
                    unbound.result,
                );
                failures.push(FailureFact {
                    kind: FailureFactKind::OperationFailed {
                        label,
                        result: unbound.result,
                    },
                    fact: unbound.fact.clone(),
                });
            } else if !paired {
                let operation =
                    permitted_operation(std::slice::from_ref(&unbound.fact), rows, unbound.result);
                changes.push(ChangeFact {
                    kind: ChangeFactKind::AttemptedFileOperation {
                        operation,
                        result: unbound.result,
                    },
                    fact: unbound.fact.clone(),
                });
            }
        }
        WorkActionKind::Command | WorkActionKind::Mcp | WorkActionKind::Tool => {
            if is_failure_result(unbound.result) {
                let label = operation_label(
                    unbound.kind,
                    std::slice::from_ref(&unbound.fact),
                    rows,
                    unbound.result,
                );
                failures.push(FailureFact {
                    kind: FailureFactKind::OperationFailed {
                        label,
                        result: unbound.result,
                    },
                    fact: unbound.fact.clone(),
                });
            }
        }
        _ => {}
    }
}

fn project_standalone_operations(
    rows: &[&Observation],
    covered_events: &BTreeSet<(String, u32)>,
    snapshot_id: Option<ReadSnapshot>,
    changes: &mut Vec<ChangeFact>,
    failures: &mut Vec<FailureFact>,
) {
    for &row in rows {
        if covered_events.contains(&(row.event_id.clone(), row.revision)) {
            continue;
        }
        match &row.kind {
            ObservationKind::Tool {
                category,
                result,
                operation,
            } => {
                let action = parse_operation_result(result);
                let fact = FactRef::from_observation(row, snapshot_id);
                if is_failure_result(action) {
                    let label = standalone_tool_label(category, operation.as_deref(), action);
                    failures.push(FailureFact {
                        kind: FailureFactKind::OperationFailed {
                            label,
                            result: action,
                        },
                        fact,
                    });
                } else if category == "file" {
                    changes.push(ChangeFact {
                        kind: ChangeFactKind::AttemptedFileOperation {
                            operation: permitted_tool_operation(operation.as_deref(), action),
                            result: action,
                        },
                        fact,
                    });
                }
            }
            ObservationKind::McpCall { result, .. } => {
                let action = parse_operation_result(result);
                if is_failure_result(action) {
                    let fact = FactRef::from_observation(row, snapshot_id);
                    let label = standalone_mcp_label(row);
                    failures.push(FailureFact {
                        kind: FailureFactKind::OperationFailed {
                            label,
                            result: action,
                        },
                        fact,
                    });
                }
            }
            _ => {}
        }
    }
}

fn project_diagnostics_and_lifecycle(
    rows: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
    failures: &mut Vec<FailureFact>,
) {
    for &row in rows {
        match &row.kind {
            ObservationKind::Diagnostic { code, severity } => {
                let severity = severity.trim().to_ascii_lowercase();
                let routine = code.trim().starts_with("unsupported_");
                if matches!(severity.as_str(), "error" | "critical" | "fatal") && !routine {
                    failures.push(FailureFact {
                        kind: FailureFactKind::DiagnosticError,
                        fact: FactRef::from_observation(row, snapshot_id),
                    });
                }
            }
            _ => {}
        }
    }
    if let Some(row) = rows
        .iter()
        .rev()
        .find(|row| matches!(row.kind, ObservationKind::Lifecycle { .. }))
        && let ObservationKind::Lifecycle { state, .. } = &row.kind
    {
        match state.as_str() {
            "failed" => failures.push(FailureFact {
                kind: FailureFactKind::TurnFailed,
                fact: FactRef::from_observation(row, snapshot_id),
            }),
            "interrupted" => failures.push(FailureFact {
                kind: FailureFactKind::TurnInterrupted,
                fact: FactRef::from_observation(row, snapshot_id),
            }),
            _ => {}
        }
    }
}

fn project_checks(
    rows: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
    checks: &mut Vec<CheckFact>,
    failures: &mut Vec<FailureFact>,
) {
    let mut latest_by_category: BTreeMap<String, &Observation> = BTreeMap::new();
    for &row in rows {
        let ObservationKind::Check { category, .. } = &row.kind else {
            continue;
        };
        if category.trim().is_empty() {
            continue;
        }
        latest_by_category.insert(category.clone(), row);
    }
    let change_times: Vec<u64> = rows
        .iter()
        .filter(|row| {
            matches!(
                row.kind,
                ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
            )
        })
        .map(|row| row.observed_at_unix_ns)
        .collect();
    for (category, row) in latest_by_category {
        let ObservationKind::Check { result, .. } = &row.kind else {
            continue;
        };
        let result = parse_check_result(result);
        let observed_at = row.observed_at_unix_ns;
        let ordering_unknown = result == CheckResult::Passed
            && (page_truncated || observed_at == 0 || change_times.iter().any(|time| *time == 0));
        let stale = result == CheckResult::Passed
            && observed_at != 0
            && change_times.iter().any(|time| *time > observed_at);
        let label = check_label(row, rows, &category);
        let fact = FactRef::from_observation(row, snapshot_id);
        if result == CheckResult::Failed {
            failures.push(FailureFact {
                kind: FailureFactKind::CheckFailed {
                    label: label.clone(),
                },
                fact: fact.clone(),
            });
        }
        checks.push(CheckFact {
            label,
            category: clean_display_text(&category),
            result,
            stale,
            ordering_unknown,
            fact,
        });
    }
    checks.sort_by(|left, right| {
        (
            left.fact.observed_at_unix_ns.unwrap_or(0),
            left.category.as_str(),
            left.fact.event_id.as_str(),
        )
            .cmp(&(
                right.fact.observed_at_unix_ns.unwrap_or(0),
                right.category.as_str(),
                right.fact.event_id.as_str(),
            ))
    });
}

fn project_git(rows: &[&Observation], snapshot_id: Option<ReadSnapshot>, git: &mut Vec<GitFact>) {
    for &row in rows {
        match &row.kind {
            ObservationKind::PullRequestRaised { repository, number } => {
                let repository = clean_display_text(repository);
                if repository.is_empty() || *number == 0 {
                    continue;
                }
                git.push(GitFact {
                    kind: GitFactKind::PullRequest {
                        repository,
                        number: *number,
                    },
                    linked_fact: None,
                    fact: FactRef::from_observation(row, snapshot_id),
                });
            }
            ObservationKind::ArtifactRevision(artifact)
                if artifact.artifact_kind == "git_commit" && artifact.is_valid() =>
            {
                git.push(GitFact {
                    kind: GitFactKind::CommitArtifact {
                        revision: artifact.revision.clone(),
                        origin: artifact.origin,
                    },
                    linked_fact: artifact.linked_fact.clone(),
                    fact: FactRef::from_observation(row, snapshot_id),
                });
            }
            _ => {}
        }
    }
}

fn is_failure_result(result: ActionResult) -> bool {
    matches!(
        result,
        ActionResult::Failed | ActionResult::Interrupted | ActionResult::Denied
    )
}

fn row_for_fact<'a>(rows: &[&'a Observation], fact: &FactRef) -> Option<&'a Observation> {
    rows.iter().copied().find(|row| {
        row.harness_id == fact.source_id
            && row.event_id == fact.event_id
            && row.revision == fact.revision
    })
}

fn permitted_operation(
    facts: &[FactRef],
    rows: &[&Observation],
    outcome: ActionResult,
) -> Option<String> {
    if matches!(outcome, ActionResult::Denied | ActionResult::Unknown) {
        return None;
    }
    let mut selected: Option<String> = None;
    for fact in facts {
        let Some(row) = row_for_fact(rows, fact) else {
            continue;
        };
        let ObservationKind::Tool {
            result,
            operation: Some(candidate),
            ..
        } = &row.kind
        else {
            continue;
        };
        let mapped = parse_operation_result(result);
        if matches!(mapped, ActionResult::Denied | ActionResult::Unknown) {
            return None;
        }
        let candidate = candidate.trim();
        if !is_valid_tool_operation(candidate) {
            continue;
        }
        let candidate = clean_display_text(candidate);
        if candidate.is_empty() {
            continue;
        }
        match &selected {
            Some(existing) if existing != &candidate => return None,
            Some(_) => {}
            None => selected = Some(candidate),
        }
    }
    selected
}

fn permitted_tool_operation(operation: Option<&str>, outcome: ActionResult) -> Option<String> {
    if matches!(outcome, ActionResult::Denied | ActionResult::Unknown) {
        return None;
    }
    let operation = operation?.trim();
    if !is_valid_tool_operation(operation) {
        return None;
    }
    let operation = clean_display_text(operation);
    (!operation.is_empty()).then_some(operation)
}

fn operation_label(
    kind: WorkActionKind,
    facts: &[FactRef],
    rows: &[&Observation],
    outcome: ActionResult,
) -> String {
    if let Some(operation) = permitted_operation(facts, rows, outcome) {
        return operation;
    }
    match kind {
        WorkActionKind::Command => "Shell command".into(),
        WorkActionKind::FileOperation => "File operation".into(),
        WorkActionKind::Mcp => mcp_label(facts, rows).unwrap_or_else(|| "MCP call".into()),
        WorkActionKind::Tool => "Tool call".into(),
        _ => "Operation".into(),
    }
}

fn mcp_label(facts: &[FactRef], rows: &[&Observation]) -> Option<String> {
    for fact in facts {
        let Some(row) = row_for_fact(rows, fact) else {
            continue;
        };
        if let ObservationKind::McpCall { server, tool, .. } = &row.kind {
            let server = server
                .as_deref()
                .map(clean_display_text)
                .filter(|value| !value.is_empty());
            let tool = tool
                .as_deref()
                .map(clean_display_text)
                .filter(|value| !value.is_empty());
            match (server, tool) {
                (Some(server), Some(tool)) => return Some(format!("{server} / {tool}")),
                (Some(server), None) => return Some(format!("server {server}")),
                (None, Some(tool)) => return Some(format!("tool {tool}")),
                (None, None) => {}
            }
        }
    }
    None
}

fn standalone_tool_label(category: &str, operation: Option<&str>, outcome: ActionResult) -> String {
    if let Some(operation) = permitted_tool_operation(operation, outcome) {
        return operation;
    }
    match category {
        "shell" => "Shell command".into(),
        "file" => "File operation".into(),
        "mcp" => "MCP call".into(),
        _ => "Tool call".into(),
    }
}

fn standalone_mcp_label(row: &Observation) -> String {
    let ObservationKind::McpCall { server, tool, .. } = &row.kind else {
        return "MCP call".into();
    };
    let server = server
        .as_deref()
        .map(clean_display_text)
        .filter(|value| !value.is_empty());
    let tool = tool
        .as_deref()
        .map(clean_display_text)
        .filter(|value| !value.is_empty());
    match (server, tool) {
        (Some(server), Some(tool)) => format!("{server} / {tool}"),
        (Some(server), None) => format!("server {server}"),
        (None, Some(tool)) => format!("tool {tool}"),
        (None, None) => "MCP call".into(),
    }
}

fn check_label(row: &Observation, rows: &[&Observation], category: &str) -> String {
    let fallback = check_category_label(category);
    let ObservationKind::Check { result, .. } = &row.kind else {
        return fallback;
    };
    let Some(operation_id) = row
        .identity
        .operation_id
        .as_deref()
        .filter(|value| !value.is_empty())
    else {
        return fallback;
    };
    let check_result = parse_check_result(result);
    let mut selected: Option<String> = None;
    for &candidate in rows {
        let ObservationKind::Tool {
            result: tool_result,
            operation: Some(operation),
            ..
        } = &candidate.kind
        else {
            continue;
        };
        if candidate.identity.operation_id.as_deref() != Some(operation_id)
            || candidate.identity.turn_id != row.identity.turn_id
            || candidate.observed_at_unix_ns != row.observed_at_unix_ns
        {
            continue;
        }
        let mapped = parse_operation_result(tool_result);
        if mapped == ActionResult::Started {
            continue;
        }
        if !same_check_outcome(check_result, mapped) {
            continue;
        }
        if matches!(mapped, ActionResult::Denied | ActionResult::Unknown) {
            return fallback;
        }
        let operation = operation.trim();
        if !is_valid_tool_operation(operation) {
            return fallback;
        }
        let operation = clean_display_text(operation);
        if operation.is_empty() {
            return fallback;
        }
        match &selected {
            Some(existing) if existing != &operation => return fallback,
            Some(_) => {}
            None => selected = Some(operation),
        }
    }
    selected.unwrap_or(fallback)
}

fn same_check_outcome(check: CheckResult, tool: ActionResult) -> bool {
    match check {
        CheckResult::Passed => matches!(
            tool,
            ActionResult::Passed | ActionResult::Succeeded | ActionResult::Completed
        ),
        CheckResult::Failed => tool == ActionResult::Failed,
        CheckResult::Unknown => tool == ActionResult::Unknown,
    }
}

fn check_category_label(category: &str) -> String {
    let category = clean_display_text(category);
    match category.to_ascii_lowercase().as_str() {
        "test" | "tests" => "tests".into(),
        "lint" => "lint".into(),
        "build" => "build".into(),
        "" => "check".into(),
        _ => category,
    }
}

fn commit_text(revision: &ArtifactRevisionValue, origin: ArtifactRevisionOrigin) -> String {
    let mut base = match origin {
        ArtifactRevisionOrigin::ProducerDeclared => "Reported commit",
        ArtifactRevisionOrigin::AuthorizedWorkspaceCapture => "Observed workspace commit",
        ArtifactRevisionOrigin::Unknown => "Recorded commit",
        ArtifactRevisionOrigin::Withheld => "Recorded commit",
    }
    .to_owned();
    let token = match revision {
        ArtifactRevisionValue::Known(token) | ArtifactRevisionValue::Partial(token) => {
            Some(clean_display_text(token))
        }
        ArtifactRevisionValue::Absent => {
            base.push_str(" · no revision");
            None
        }
        ArtifactRevisionValue::Unknown => {
            base.push_str(" · revision unknown");
            None
        }
        ArtifactRevisionValue::Withheld => {
            base.push_str(" · revision withheld");
            None
        }
        ArtifactRevisionValue::NotApplicable => None,
    };
    if let Some(token) = token.filter(|token| !token.is_empty()) {
        base.push(' ');
        base.push_str(&token);
    }
    if matches!(revision, ArtifactRevisionValue::Partial(_)) {
        base.push_str(" (partial)");
    }
    if matches!(
        origin,
        ArtifactRevisionOrigin::Unknown | ArtifactRevisionOrigin::Withheld
    ) {
        base.push_str(" · provenance unknown");
    }
    base
}

fn file_count_line(count: u64, qualifier: &str) -> String {
    format!(
        "{count} file{} changed ({qualifier})",
        if count == 1 { "" } else { "s" }
    )
}

fn push_unique(lines: &mut Vec<String>, text: String) {
    if text.trim().is_empty() || lines.iter().any(|existing| existing == &text) {
        return;
    }
    lines.push(text);
}

fn clean_display_text(text: &str) -> String {
    let filtered: String = text
        .chars()
        .filter(|ch| !ch.is_control() && !is_bidi(*ch))
        .collect();
    let collapsed = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.len() <= MAX_DISPLAY_BYTES {
        return collapsed;
    }
    let mut end = 0;
    for (index, ch) in collapsed.char_indices() {
        let next = index + ch.len_utf8();
        if next > MAX_DISPLAY_BYTES.saturating_sub('…'.len_utf8()) {
            break;
        }
        end = next;
    }
    if end == 0 {
        return String::new();
    }
    format!("{}…", &collapsed[..end])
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

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{ExtensionId, FileChange, FileEdit, ObservationIdentity};
    use agenturm_protocol::observation::ArtifactRevisionObservation;

    const SOURCE: &str = "harness.synthetic-outcome";
    const SESSION: &str = "session-outcome";
    const WORKER: &str = "worker-outcome";
    const TURN: &str = "turn-outcome";

    fn scope() -> OutcomeScope {
        OutcomeScope::new(SOURCE, SESSION)
            .worker(Some(WORKER))
            .turn(Some(TURN))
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

    fn edit(event_id: &str, at: u64, added: u16, updated: u16) -> Observation {
        let mut row = observation(
            event_id,
            at,
            ObservationKind::FileEdit(FileEdit {
                added,
                updated,
                ..FileEdit::default()
            }),
        );
        row.identity.operation_id = Some(format!("op-{event_id}"));
        row
    }

    fn tool(
        event_id: &str,
        at: u64,
        category: &str,
        result: &str,
        operation: Option<&str>,
    ) -> Observation {
        let mut row = observation(
            event_id,
            at,
            ObservationKind::Tool {
                category: category.into(),
                result: result.into(),
                operation: operation.map(str::to_owned),
            },
        );
        row.identity.operation_id = Some(format!("op-{event_id}"));
        row
    }

    fn check(event_id: &str, at: u64, category: &str, result: &str) -> Observation {
        observation(
            event_id,
            at,
            ObservationKind::Check {
                category: category.into(),
                result: result.into(),
            },
        )
    }

    fn projection(rows: &[Observation]) -> ObservedOutcomeProjection {
        project(rows, &scope(), Some(ReadSnapshot::from(7)), false)
    }

    fn outcome(rows: &[Observation]) -> ObservedOutcome {
        projection(rows).observed()
    }

    #[test]
    fn successful_edit_is_reported_while_attempt_only_never_becomes_a_change() {
        let edit_row = edit("edit", 10, 3, 1);
        let projected = projection(std::slice::from_ref(&edit_row));
        assert_eq!(projected.changes.len(), 1);
        assert_eq!(
            projected.changes[0].kind,
            ChangeFactKind::ReportedEdit {
                added: 3,
                updated: 1,
                deleted: 0,
                moved: 0
            }
        );
        assert_eq!(projected.changes[0].fact.event_id, "edit");
        assert_eq!(projected.changes[0].fact.revision, 0);
        assert_eq!(
            projected.changes[0].fact.operation_id.as_deref(),
            Some("op-edit")
        );
        assert_eq!(
            projected.changes[0].fact.snapshot_id,
            Some(ReadSnapshot::from(7))
        );
        let observed = projected.observed();
        assert_eq!(observed.changes, vec!["4 files changed (reported)"]);
        assert!(observed.checks.is_empty());
        assert!(observed.failures.is_empty());

        // A started generic file operation is an attempt, not a file count.
        let attempt = tool("attempt", 20, "file", "started", Some("edit"));
        let observed = outcome(std::slice::from_ref(&attempt));
        assert_eq!(
            observed.changes,
            vec!["edit started · not a confirmed change"]
        );
        assert!(
            observed
                .changes
                .iter()
                .all(|line| !line.contains("files changed")),
            "{:?}",
            observed.changes
        );
        assert!(observed.failures.is_empty());
    }

    #[test]
    fn generic_file_success_without_typed_edit_stays_unconfirmed() {
        let succeeded = tool("file-success", 20, "file", "succeeded", Some("write"));
        let observed = outcome(std::slice::from_ref(&succeeded));
        assert_eq!(
            observed.changes,
            vec!["write completed · change not confirmed"]
        );
        assert!(observed.failures.is_empty());

        // A read-only or unknown file operation never becomes a change count.
        let read = tool("read", 21, "file", "succeeded", Some("read"));
        let observed = outcome(std::slice::from_ref(&read));
        assert!(observed.changes.is_empty());
        assert!(observed.failures.is_empty());
    }

    #[test]
    fn failed_file_operation_is_an_actionable_failure_not_a_change() {
        let failed = tool("file-failed", 20, "file", "failed", Some("edit"));
        let projected = projection(std::slice::from_ref(&failed));
        assert!(projected.changes.is_empty());
        assert_eq!(projected.failures.len(), 1);
        assert_eq!(projected.failures[0].fact.event_id, "file-failed");
        let observed = projected.observed();
        assert_eq!(observed.failures, vec!["edit failed"]);
        assert!(observed.changes.is_empty());
    }

    #[test]
    fn passing_failing_and_missing_checks_are_distinguished_without_guessing() {
        let passed = check("test-pass", 10, "test", "passed");
        let observed = outcome(std::slice::from_ref(&passed));
        assert_eq!(observed.checks, vec!["tests passed"]);
        assert!(observed.failures.is_empty());

        let count_label = check("count-pass", 11, "18 tests", "passed");
        let observed = outcome(std::slice::from_ref(&count_label));
        assert_eq!(observed.checks, vec!["18 tests passed"]);
        assert!(observed.failures.is_empty());

        // A check paired with a bounded shell operation uses its safe name.
        let mut failed = check("cargo-fail", 20, "test", "failed");
        failed.identity.operation_id = Some("cargo-op".into());
        let mut shell = tool("cargo-tool", 20, "shell", "failed", Some("cargo test"));
        shell.identity.operation_id = Some("cargo-op".into());
        let projected = projection(&[failed, shell]);
        let observed = projected.observed();
        assert_eq!(observed.checks, vec!["cargo test failed"]);
        assert_eq!(observed.failures, vec!["cargo test failed"]);
        assert_eq!(projected.checks[0].fact.event_id, "cargo-fail");

        // A later passing retry supersedes the earlier failure.
        let retry = check("test-retry", 30, "test", "passed");
        let observed = outcome(&[check("test-first", 10, "test", "failed"), retry]);
        assert_eq!(observed.checks, vec!["tests passed"]);
        assert!(observed.failures.is_empty());

        // A pass before a later edit is stale, never a current verified pass.
        let edit_row = edit("edit-after", 30, 1, 0);
        let observed = outcome(&[check("test-pass", 10, "test", "passed"), edit_row]);
        assert_eq!(
            observed.checks,
            vec!["tests passed · stale after later change"]
        );
        assert!(observed.failures.is_empty());

        // No check observation at all is not a failure.
        let edit_row = edit("edit-no-check", 10, 1, 0);
        let observed = outcome(&[edit_row]);
        assert!(observed.checks.is_empty());
        assert!(observed.failures.is_empty());
    }

    #[test]
    fn reported_counts_and_verified_counts_stay_separate() {
        let observed = outcome(&[edit("reported", 10, 2, 0)]);
        assert_eq!(observed.changes, vec!["2 files changed (reported)"]);
        assert!(
            observed
                .changes
                .iter()
                .all(|line| !line.contains("verified")),
            "{:?}",
            observed.changes
        );

        let verified = ObservedOutcomeProjection {
            changes: vec![ChangeFact {
                kind: ChangeFactKind::VerifiedMutation { files: 1 },
                fact: FactRef::from_observation(&edit("verified", 10, 1, 0), None),
            }],
            ..Default::default()
        }
        .observed();
        assert_eq!(verified.changes, vec!["1 file changed (verified)"]);
    }

    #[test]
    fn git_facts_require_typed_observations_and_keep_reported_claims_qualified() {
        let mut pull = observation(
            "pr",
            10,
            ObservationKind::PullRequestRaised {
                repository: "owner/repo".into(),
                number: 42,
            },
        );
        pull.identity.operation_id = Some("op-pr".into());
        let mut commit = observation(
            "commit",
            20,
            ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
                artifact_kind: "git_commit".into(),
                revision: ArtifactRevisionValue::Known("abc123def456".into()),
                origin: ArtifactRevisionOrigin::ProducerDeclared,
                linked_fact: None,
            }),
        );
        commit.identity.operation_id = Some("op-commit".into());
        let projected = projection(&[pull, commit]);
        let observed = projected.observed();
        assert_eq!(
            observed.git,
            vec![
                "Pull request #42 · owner/repo",
                "Reported commit abc123def456",
            ]
        );
        assert!(
            observed.git.iter().all(|line| !line.contains("verified")),
            "{:?}",
            observed.git
        );

        // Authorized workspace capture is observed state, not an agent edit,
        // and a workspace artifact kind never becomes Git activity.
        let ambient = observation(
            "workspace-commit",
            30,
            ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
                artifact_kind: "git_commit".into(),
                revision: ArtifactRevisionValue::Known("deadbeef".into()),
                origin: ArtifactRevisionOrigin::AuthorizedWorkspaceCapture,
                linked_fact: None,
            }),
        );
        let workspace = observation(
            "workspace",
            31,
            ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
                artifact_kind: "workspace".into(),
                revision: ArtifactRevisionValue::Known("sha256:aaaa".into()),
                origin: ArtifactRevisionOrigin::AuthorizedWorkspaceCapture,
                linked_fact: None,
            }),
        );
        let observed = outcome(&[ambient, workspace]);
        assert_eq!(observed.git, vec!["Observed workspace commit deadbeef"]);
        assert!(observed.changes.is_empty());

        // Agent prose and free-form activity never become verified Git counts.
        let mut message = observation(
            "assistant-claim",
            40,
            ObservationKind::Message {
                role: "assistant".into(),
            },
        );
        message.identity.operation_id = None;
        let mut activity = observation(
            "activity-claim",
            41,
            ObservationKind::Activity {
                category: "pushed 3 branches".into(),
            },
        );
        activity.identity.operation_id = None;
        let shell = tool("git-shell", 42, "shell", "succeeded", Some("git branch"));
        let observed = outcome(&[message, activity, shell]);
        assert!(observed.git.is_empty());
        assert!(observed.changes.is_empty());
        assert!(observed.checks.is_empty());
        assert!(observed.failures.is_empty());
    }

    #[test]
    fn scope_identity_revision_and_failures_stay_exact() {
        let mut own = edit("own", 10, 1, 0);
        own.revision = 2;
        let mut stale_revision = own.clone();
        stale_revision.revision = 1;
        stale_revision.kind = ObservationKind::FileEdit(FileEdit {
            added: 9,
            ..FileEdit::default()
        });
        let mut other_worker = edit("other-worker", 10, 5, 0);
        other_worker.identity.worker_id = Some("sibling".into());
        let mut other_turn = edit("other-turn", 10, 7, 0);
        other_turn.identity.turn_id = Some("prior".into());
        let mut other_source = edit("other-source", 10, 8, 0);
        other_source.harness_id = ExtensionId::parse("harness.sibling").unwrap();
        let mut failed = tool("failed", 20, "shell", "failed", Some("cargo test"));
        failed.event_id = "failed".into();
        let projected = projection(&[
            stale_revision,
            own,
            other_worker,
            other_turn,
            other_source,
            failed,
        ]);
        assert_eq!(projected.changes.len(), 1);
        assert_eq!(projected.changes[0].fact.event_id, "own");
        assert_eq!(projected.changes[0].fact.revision, 2);
        assert_eq!(
            projected.changes[0].kind,
            ChangeFactKind::ReportedEdit {
                added: 1,
                updated: 0,
                deleted: 0,
                moved: 0
            }
        );
        assert_eq!(projected.failures.len(), 1);
        assert_eq!(projected.failures[0].fact.event_id, "failed");
        assert_eq!(
            projected.observed().changes,
            vec!["1 file changed (reported)"]
        );
        assert_eq!(projected.observed().failures, vec!["cargo test failed"]);

        // Diagnostic errors and failed lifecycle are actionable; collection
        // notices and completed turns are not failures.
        let mut error = observation(
            "error",
            30,
            ObservationKind::Diagnostic {
                code: "source_read_failed".into(),
                severity: "error".into(),
            },
        );
        error.identity.operation_id = None;
        let mut notice = observation(
            "notice",
            31,
            ObservationKind::Diagnostic {
                code: "unsupported_record".into(),
                severity: "error".into(),
            },
        );
        notice.identity.operation_id = None;
        let mut lifecycle = observation(
            "failed-life",
            32,
            ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: None,
            },
        );
        lifecycle.identity.operation_id = None;
        let observed = outcome(&[error, notice, lifecycle]);
        assert!(observed.checks.is_empty());
        assert_eq!(
            observed.failures,
            vec!["Reported error", "Turn failed"],
            "{:?}",
            observed.failures
        );
    }

    #[test]
    fn ambient_workspace_activity_and_agent_claims_never_become_edits_or_checks() {
        let read = tool("read", 10, "file", "succeeded", Some("read"));
        let mut activity = observation(
            "activity",
            20,
            ObservationKind::Activity {
                category: "4 files changed · tests passed".into(),
            },
        );
        activity.identity.operation_id = None;
        let mut message = observation(
            "message",
            21,
            ObservationKind::Message {
                role: "assistant".into(),
            },
        );
        message.identity.operation_id = None;
        let observed = outcome(&[read, activity, message]);
        assert!(observed.changes.is_empty());
        assert!(observed.checks.is_empty());
        assert!(observed.git.is_empty());
        assert!(observed.failures.is_empty());

        // No admitted observations is absence of evidence, not failure.
        let observed = outcome(&[]);
        assert!(observed.is_empty());
    }

    #[test]
    fn file_change_targets_are_reported_and_never_verified() {
        let mut change = observation(
            "change",
            10,
            ObservationKind::FileChange(FileChange {
                files: 4,
                digest: "a".repeat(64),
            }),
        );
        change.identity.operation_id = Some("op-change".into());
        let projected = projection(&[change]);
        assert_eq!(projected.changes.len(), 1);
        assert_eq!(
            projected.changes[0].kind,
            ChangeFactKind::ReportedTarget { files: 4 }
        );
        let observed = projected.observed();
        assert_eq!(observed.changes, vec!["4 files changed (reported)"]);
        assert!(observed.failures.is_empty());
    }
}
