//! Typed developer work-log projection from admitted observations.
//!
//! One bounded retained page in, one chronological list of developer
//! actions out. Metrics, usage, cost, host samples and trace dumps never
//! produce rows. Start/finish records for one operation occurrence are
//! correlated into a single entry; reused operation ids in another turn,
//! worker or source stay separate; a turnless result never inherits the
//! visible turn. Missing command, directory, exit code, target or
//! arguments stay explicitly "not captured" — the projection invents
//! nothing the retained evidence did not record.

use std::collections::{BTreeMap, BTreeSet};

use agenturm_kernel::operation_lifecycle::{OperationKey, reduce_operations};
use agenturm_kernel::turn_lifecycle::{
    TurnKey, TurnTransition, TurnTransitionKind, reduce_turn_lifecycles,
};
use agenturm_kernel::work_summary::{ChangeEvidence, FactRef};
use agenturm_kernel::{
    MetricRow, Observation, ObservationKind, ObservationPosition, ReadSnapshot, is_lifecycle_state,
};
use agenturm_ui::work_log::provider_label;
use agenturm_ui::{
    EvidenceRow, EvidenceSpec, EvidenceTable, WorkActor, WorkAgent, WorkEditCounts, WorkLogAction,
    WorkLogCoverage, WorkLogEntry, WorkLogEntryId, WorkLogPage, WorkLogResult,
};

use super::{metric, observation_order, timestamp_at};
use crate::inspector_activity::operation_detail;

pub(super) const WORK_LOG: EvidenceSpec = EvidenceSpec {
    title: "Work log",
    inspector: "Selected operation",
    columns: &[("Time", 2), ("Actor", 2), ("Action", 5), ("Result", 2)],
    empty: "No recorded work on this page.",
};

type StandaloneKey<'a> = (
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    String,
);

struct ActionCandidate<'a> {
    rows: Vec<&'a Observation>,
    operation_key: Option<OperationKey>,
    from_invocation: bool,
    merged: bool,
}

/// Project one exact session page. `worker_id = None` on the session means
/// its retained page already scopes the evidence; entries keep their own
/// worker identity regardless.
pub(crate) fn project_session(
    evidence: &[&Observation],
    agent: WorkAgent,
    snapshot_id: ReadSnapshot,
    truncated: bool,
) -> WorkLogPage {
    project(evidence, snapshot_id, truncated, agent)
}

/// Project a workspace page. Every entry keeps its exact source/session
/// attribution; the table context states that an exact agent log needs a
/// selected session (`s`), so agents are never an anonymous timeline.
pub(super) fn project_workspace(
    evidence: &[&Observation],
    snapshot_id: ReadSnapshot,
    truncated: bool,
) -> WorkLogPage {
    project(
        evidence,
        snapshot_id,
        truncated,
        WorkAgent::new("all authorized sources", "all agents on this page"),
    )
}

fn project(
    evidence: &[&Observation],
    snapshot_id: ReadSnapshot,
    truncated: bool,
    agent: WorkAgent,
) -> WorkLogPage {
    // Latest revision per source/event wins (same anti-correction rule as
    // turn_review::project): a correction cannot resurrect a superseded
    // outcome, and its corrected identity is the one that is used.
    let mut latest: BTreeMap<(&str, &str), &Observation> = BTreeMap::new();
    for &row in evidence {
        let current = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }
    let mut rows: Vec<&Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|&row| observation_order(row));

    let older = truncated
        .then(|| rows.first())
        .flatten()
        .map(|row| position(row, snapshot_id));

    let evidence_refs: Vec<&Observation> = rows.to_vec();
    let mut consumed: BTreeSet<(String, String, u32)> = BTreeSet::new();
    let mut entries: Vec<WorkLogEntry> = Vec::new();

    // E02 shared turn lifecycle reducer: repeated running evidence collapses
    // only inside one exact confirmed turn; pause/resume/failure/interruption
    // and completion transitions stay distinct, and a truncated page never
    // invents the initial start.
    let lifecycles = reduce_turn_lifecycles(&evidence_refs, Some(snapshot_id), truncated);
    let mut lifecycle_rows: BTreeMap<TurnKey, Vec<&Observation>> = BTreeMap::new();
    for &row in &rows {
        if matches!(&row.kind, ObservationKind::Lifecycle { state, .. } if is_lifecycle_state(state))
            && let Some(key) = TurnKey::from_observation(row)
        {
            lifecycle_rows.entry(key).or_default().push(row);
        }
    }
    for turn in &lifecycles {
        let turn_rows = lifecycle_rows.get(&turn.key);
        for transition in &turn.transitions {
            let Some(row) = lookup_fact(&rows, &transition.fact) else {
                continue;
            };
            if let Some(entry) = entry_from_transition(transition, row, snapshot_id) {
                entries.push(entry);
            }
        }
        if turn.started().is_none()
            && let Some(first) = turn_rows.and_then(|rows| rows.first().copied())
            && matches!(&first.kind, ObservationKind::Lifecycle { state, .. } if state == "running")
        {
            entries.push(entry_from_progress(first, snapshot_id));
        }
        if let Some(turn_rows) = turn_rows {
            for &row in turn_rows {
                consumed.insert(row_key(row));
            }
        }
    }

    // E03 shared operation reducer: confirmed start/result cycles display once,
    // unbound results stay standalone, and reported changes are never promoted
    // to verified mutations. Typed enriched facts (Check, PullRequestRaised,
    // FileEdit/FileChange) co-occurring with a generic Tool row for one exact
    // native occurrence enrich that action instead of adding a duplicate row.
    let operations = reduce_operations(&evidence_refs, Some(snapshot_id));
    let mut candidates: Vec<ActionCandidate<'_>> = Vec::new();
    for invocation in &operations.invocations {
        let invocation_rows: Vec<&Observation> = invocation
            .facts
            .iter()
            .filter_map(|fact| lookup_fact(&rows, fact))
            .collect();
        if invocation_rows.is_empty() {
            continue;
        }
        candidates.push(ActionCandidate {
            rows: invocation_rows,
            operation_key: Some(invocation.key.clone()),
            from_invocation: true,
            merged: false,
        });
    }
    let mut unbound_groups: BTreeMap<(OperationKey, String), Vec<&Observation>> = BTreeMap::new();
    let mut unbound_standalone: Vec<&Observation> = Vec::new();
    for unbound in &operations.unbound_results {
        let Some(row) = lookup_fact(&rows, &unbound.fact) else {
            continue;
        };
        match &unbound.key {
            // Exact identity plus kind only: result facts of one unbound
            // operation occurrence stay together; missing identity never
            // correlates by time or text.
            Some(key) => unbound_groups
                .entry((key.clone(), format!("{:?}", unbound.kind)))
                .or_default()
                .push(row),
            None => unbound_standalone.push(row),
        }
    }
    for ((key, _kind), mut group) in unbound_groups {
        group.sort_unstable_by_key(|&row| observation_order(row));
        candidates.push(ActionCandidate {
            rows: group,
            operation_key: Some(key),
            from_invocation: false,
            merged: false,
        });
    }
    for row in unbound_standalone {
        candidates.push(ActionCandidate {
            rows: vec![row],
            operation_key: None,
            from_invocation: false,
            merged: false,
        });
    }

    let mut typed_enriched: Vec<&Observation> = Vec::new();
    for change in &operations.reported_changes {
        if matches!(
            change.evidence,
            ChangeEvidence::ReportedEdit | ChangeEvidence::ReportedTarget
        ) && let Some(row) = lookup_fact(&rows, &change.fact)
        {
            typed_enriched.push(row);
        }
    }
    for &row in &rows {
        if matches!(
            row.kind,
            ObservationKind::Check { .. } | ObservationKind::PullRequestRaised { .. }
        ) {
            typed_enriched.push(row);
        }
    }
    for typed in typed_enriched {
        let best = candidates
            .iter()
            .enumerate()
            .filter(|(_, candidate)| !candidate.merged)
            .filter_map(|(index, candidate)| {
                generic_match_score(&candidate.rows, typed).map(|score| (score, index))
            })
            .max_by_key(|&(score, index)| (score, index));
        if let Some((_, index)) = best {
            candidates[index].rows.push(typed);
        }
    }

    // A later generic tool result with the same exact operation identity (for
    // example a tool-result kind transition) still belongs to the one typed
    // edit action when that edit candidate has no result yet.
    let mut edit_candidates_by_key: BTreeMap<OperationKey, Vec<usize>> = BTreeMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        if candidate.merged {
            continue;
        }
        if candidate.rows.iter().any(|row| {
            matches!(
                row.kind,
                ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
            )
        }) && let Some(key) = &candidate.operation_key
        {
            edit_candidates_by_key
                .entry(key.clone())
                .or_default()
                .push(index);
        }
    }
    for (key, indices) in edit_candidates_by_key {
        let [target] = indices.as_slice() else {
            continue;
        };
        let target = *target;
        if has_terminal_result(&candidates[target].rows) {
            continue;
        }
        for index in 0..candidates.len() {
            if index == target || candidates[index].merged || candidates[index].from_invocation {
                continue;
            }
            if candidates[index].operation_key.as_ref() != Some(&key) {
                continue;
            }
            if !candidates[index]
                .rows
                .iter()
                .all(|row| matches!(row.kind, ObservationKind::Tool { .. }) && !is_started(row))
            {
                continue;
            }
            let source_rows = std::mem::take(&mut candidates[index].rows);
            candidates[index].merged = true;
            candidates[target].rows.extend(source_rows);
        }
    }

    for candidate in &candidates {
        if candidate.merged {
            continue;
        }
        let mut candidate_rows = candidate.rows.clone();
        candidate_rows.sort_unstable_by_key(|&row| observation_order(row));
        if let Some(entry) = entry_from_segment(&candidate_rows, snapshot_id) {
            entries.push(entry);
        }
        for row in candidate_rows {
            consumed.insert(row_key(row));
        }
    }

    // Remaining admitted facts: unresolved starts without an operation key,
    // turnless lifecycle rows, checks, decisions, declarations and diagnostics.
    // Repeated identical declarations on one exact operation occurrence share
    // one entry; distinct actions and states are never merged by time/text.
    let mut standalone_groups: BTreeMap<StandaloneKey<'_>, Vec<&Observation>> = BTreeMap::new();
    for &row in &rows {
        if excluded(&row.kind) || consumed.contains(&row_key(row)) {
            continue;
        }
        match &row.kind {
            // An unconfirmed turnless running row is progress, never a
            // confirmed start — on complete and truncated pages alike.
            ObservationKind::Lifecycle { state, .. } if state == "running" => {
                entries.push(entry_from_progress(row, snapshot_id));
            }
            ObservationKind::Lifecycle { .. }
            | ObservationKind::Tool { .. }
            | ObservationKind::McpCall { .. }
            | ObservationKind::FileEdit(_)
            | ObservationKind::FileChange(_) => {
                if let Some(entry) = entry_from_segment(&[row], snapshot_id) {
                    entries.push(entry);
                }
            }
            _ => {
                if let (Some(session_id), Some(operation_id)) = (
                    row.identity.session_id.as_deref(),
                    row.identity.operation_id.as_deref(),
                ) && let Some(fingerprint) = standalone_fingerprint(row)
                {
                    let key = (
                        row.harness_id.as_str(),
                        Some(session_id),
                        row.identity.worker_id.as_deref(),
                        row.identity.turn_id.as_deref(),
                        operation_id,
                        fingerprint,
                    );
                    standalone_groups.entry(key).or_default().push(row);
                } else if let Some(entry) = entry_from_segment(&[row], snapshot_id) {
                    entries.push(entry);
                }
            }
        }
    }
    for group in standalone_groups.into_values() {
        if let Some(first) = group.first().copied()
            && let Some(entry) = entry_from_segment(&[first], snapshot_id)
        {
            entries.push(entry);
        }
    }

    entries.sort_unstable_by(|a, b| {
        (
            a.observed_at_unix_ns,
            &a.id.source_id,
            &a.id.session_id,
            a.id.worker_id.as_deref().unwrap_or(""),
            a.id.turn_id.as_deref().unwrap_or(""),
            a.id.operation_id.as_deref().unwrap_or(""),
            &a.id.invocation.event_id,
            a.id.invocation.revision,
        )
            .cmp(&(
                b.observed_at_unix_ns,
                &b.id.source_id,
                &b.id.session_id,
                b.id.worker_id.as_deref().unwrap_or(""),
                b.id.turn_id.as_deref().unwrap_or(""),
                b.id.operation_id.as_deref().unwrap_or(""),
                &b.id.invocation.event_id,
                b.id.invocation.revision,
            ))
    });

    let mut known_workers: Vec<Option<String>> = Vec::new();
    for entry in &entries {
        if !known_workers.contains(&entry.id.worker_id) {
            known_workers.push(entry.id.worker_id.clone());
        }
    }

    WorkLogPage {
        agent,
        entries,
        older,
        newer: None,
        coverage: WorkLogCoverage {
            partial: truncated,
            known_workers,
        },
    }
}

fn position(row: &Observation, snapshot_id: ReadSnapshot) -> ObservationPosition {
    ObservationPosition {
        observed_at_unix_ns: row.observed_at_unix_ns,
        harness_id: row.harness_id.as_str().to_owned(),
        event_id: row.event_id.clone(),
        revision: row.revision,
        snapshot_id,
    }
}

/// Metrics, usage, cost, host samples and trace-internal records are not
/// developer work and never appear in the log (they keep their own views).
fn excluded(kind: &ObservationKind) -> bool {
    matches!(
        kind,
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
            | ObservationKind::InternalReview(_)
            | ObservationKind::Relationship { .. }
    )
}

fn is_started(row: &Observation) -> bool {
    match &row.kind {
        ObservationKind::Tool { result, .. } => result == "started",
        ObservationKind::McpCall { result, .. } => result == "started",
        _ => false,
    }
}

fn row_key(row: &Observation) -> (String, String, u32) {
    (
        row.harness_id.as_str().to_owned(),
        row.event_id.clone(),
        row.revision,
    )
}

fn lookup_fact<'a>(rows: &[&'a Observation], fact: &FactRef) -> Option<&'a Observation> {
    rows.iter().copied().find(|row| {
        row.harness_id.as_str() == fact.source_id.as_str()
            && row.event_id.as_str() == fact.event_id.as_str()
            && row.revision == fact.revision
    })
}

/// Exact occurrence identity shared by generic Tool and typed enriched facts
/// emitted for one native action: source, session, worker, turn, operation and
/// timestamp all match, with usable session and operation identities.
fn same_occurrence_identity_time(left: &Observation, right: &Observation) -> bool {
    let Some(session) = left
        .identity
        .session_id
        .as_deref()
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    let Some(operation) = left
        .identity
        .operation_id
        .as_deref()
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    left.harness_id == right.harness_id
        && left.identity.scope == right.identity.scope
        && right.identity.session_id.as_deref() == Some(session)
        && left.identity.worker_id == right.identity.worker_id
        && left.identity.turn_id == right.identity.turn_id
        && right.identity.operation_id.as_deref() == Some(operation)
        && left.observed_at_unix_ns == right.observed_at_unix_ns
}

fn same_outcome_class(left: WorkLogResult, right: WorkLogResult) -> bool {
    let class = |result| match result {
        WorkLogResult::Succeeded | WorkLogResult::Passed | WorkLogResult::Completed => 0_u8,
        WorkLogResult::Failed => 1,
        WorkLogResult::Interrupted => 2,
        WorkLogResult::Denied => 3,
        WorkLogResult::Started => 4,
        WorkLogResult::Recorded => 5,
        WorkLogResult::Unknown => 6,
    };
    class(left) == class(right)
}

/// Map generic Tool and typed result strings through the shared vocabulary so
/// e.g. a generic shell `succeeded` and a typed Check `passed` are one outcome.
fn same_mapped_result(generic_raw: &str, typed_raw: &str, typed_is_check: bool) -> bool {
    same_outcome_class(
        map_result(generic_raw, false),
        map_result(typed_raw, typed_is_check),
    )
}

/// Return a confidence score when a typed enriched fact co-occurs with a
/// generic Tool row of the same exact native occurrence.
fn generic_match_score(rows: &[&Observation], typed: &Observation) -> Option<u8> {
    let mut best: Option<u8> = None;
    for &row in rows {
        let ObservationKind::Tool { category, result } = &row.kind else {
            continue;
        };
        if !same_occurrence_identity_time(row, typed) {
            continue;
        }
        let started = result == "started" || result == "running";
        let score =
            match &typed.kind {
                ObservationKind::Check {
                    result: typed_result,
                    ..
                } => {
                    if started || !same_mapped_result(result, typed_result, true) {
                        continue;
                    }
                    3
                }
                ObservationKind::PullRequestRaised { .. } => {
                    if started
                        || !same_outcome_class(map_result(result, false), WorkLogResult::Succeeded)
                    {
                        continue;
                    }
                    3
                }
                ObservationKind::FileEdit(_) | ObservationKind::FileChange(_) => {
                    if category == "file" { 3 } else { 1 }
                }
                _ => continue,
            };
        best = Some(best.map_or(score, |existing| existing.max(score)));
    }
    best
}

fn has_terminal_result(rows: &[&Observation]) -> bool {
    rows.iter()
        .any(|&row| result_of(row).is_some_and(|raw| raw != "started"))
}

/// Semantic identity for grouping repeated identical declarations that share
/// one exact operation occurrence. Distinct states/results remain separate.
fn standalone_fingerprint(row: &Observation) -> Option<String> {
    match &row.kind {
        ObservationKind::SessionStarted => Some("session-started".into()),
        ObservationKind::SessionEnded => Some("session-ended".into()),
        ObservationKind::Activity { category } => Some(format!("activity:{category}")),
        ObservationKind::Message { role } if role == "user" => Some(format!("message:{role}")),
        ObservationKind::Message { .. } => None,
        ObservationKind::PermissionDecision(decision) => {
            Some(super::permissions::presentation(row, decision).fingerprint())
        }
        ObservationKind::NativeRequest(request) => Some(format!("native-request:{request:?}")),
        ObservationKind::WorkerSpawn(spawn) => {
            Some(format!("worker-spawn:{}", spawn.child_worker_id))
        }
        ObservationKind::WorkerLaunch(launch) => {
            Some(format!("worker-launch:{}", launch.child_worker_id))
        }
        ObservationKind::PullRequestRaised { repository, number } => {
            Some(format!("pull-request:{repository}#{number}"))
        }
        ObservationKind::Diagnostic { code, severity } => {
            Some(format!("diagnostic:{code}:{severity}"))
        }
        ObservationKind::Check { category, result } => Some(format!("check:{category}:{result}")),
        _ => None,
    }
}

fn entry_from_transition(
    transition: &TurnTransition,
    row: &Observation,
    snapshot_id: ReadSnapshot,
) -> Option<WorkLogEntry> {
    let (text, result) = match transition.kind {
        TurnTransitionKind::Started => ("Turn started", WorkLogResult::Started),
        TurnTransitionKind::Resumed => ("Turn resumed", WorkLogResult::Started),
        TurnTransitionKind::Paused => ("Turn paused", WorkLogResult::Recorded),
        TurnTransitionKind::Completed => ("Turn completed", WorkLogResult::Completed),
        TurnTransitionKind::Failed => ("Turn failed", WorkLogResult::Failed),
        TurnTransitionKind::Interrupted => ("Turn interrupted", WorkLogResult::Interrupted),
    };
    let label = match transition.reason_code.as_deref() {
        Some(reason) => format!("{text} · {reason}"),
        None => text.into(),
    };
    Some(lifecycle_entry(
        row,
        snapshot_id,
        label,
        result,
        transition.reason_code.clone(),
    ))
}

/// A truncated page can show a leading running stretch without its initial
/// start. Preserve that progress as a recorded non-start row.
fn entry_from_progress(row: &Observation, snapshot_id: ReadSnapshot) -> WorkLogEntry {
    let reason = match &row.kind {
        ObservationKind::Lifecycle { reason_code, .. } => reason_code.clone(),
        _ => None,
    };
    let label = match reason.as_deref() {
        Some(reason) => format!("Turn running · {reason}"),
        None => "Turn running".into(),
    };
    lifecycle_entry(row, snapshot_id, label, WorkLogResult::Recorded, reason)
}

fn lifecycle_entry(
    row: &Observation,
    snapshot_id: ReadSnapshot,
    label: String,
    result: WorkLogResult,
    result_reason: Option<String>,
) -> WorkLogEntry {
    WorkLogEntry {
        id: WorkLogEntryId {
            source_id: row.harness_id.as_str().to_owned(),
            session_id: row.identity.session_id.clone().unwrap_or_default(),
            worker_id: row.identity.worker_id.clone(),
            turn_id: row.identity.turn_id.clone(),
            operation_id: row.identity.operation_id.clone(),
            invocation: position(row, snapshot_id),
            result: None,
        },
        observed_at_unix_ns: row.observed_at_unix_ns,
        actor: WorkActor::from_worker(row.identity.worker_id.as_deref()),
        action: WorkLogAction::Lifecycle,
        result,
        label,
        target: None,
        command: None,
        directory: None,
        exit_code: None,
        mcp_server: None,
        mcp_tool: None,
        check_category: None,
        edit_counts: None,
        result_reason,
        detail: None,
    }
}

fn result_of(row: &Observation) -> Option<String> {
    match &row.kind {
        ObservationKind::Tool { result, .. } | ObservationKind::McpCall { result, .. } => {
            Some(result.clone())
        }
        ObservationKind::Check { result, .. } => Some(result.clone()),
        _ => None,
    }
}

fn map_result(raw: &str, is_check: bool) -> WorkLogResult {
    match raw.to_ascii_lowercase().as_str() {
        "started" | "running" => WorkLogResult::Started,
        "passed" => WorkLogResult::Passed,
        "completed" => WorkLogResult::Completed,
        "succeeded" | "success" | "ok" if !is_check => WorkLogResult::Succeeded,
        "failed" | "failure" | "error" => WorkLogResult::Failed,
        "interrupted" => WorkLogResult::Interrupted,
        "denied" => WorkLogResult::Denied,
        "recorded" => WorkLogResult::Recorded,
        _ => WorkLogResult::Unknown,
    }
}

/// Drop a generic Tool result when a typed fact with explicit result from the
/// same native occurrence (same timestamp and mapped outcome) already carries
/// the operation. Edits and pull requests keep the generic row because the
/// typed fact has no result field of its own and must not lose it.
fn dedup_occurrence<'a>(rows: &[&'a Observation]) -> Vec<&'a Observation> {
    rows.iter()
        .copied()
        .filter(|row| {
            if !matches!(row.kind, ObservationKind::Tool { .. }) {
                return true;
            }
            // A shell start is the invocation, never a duplicate.
            if is_started(row) {
                return true;
            }
            let Some(generic) = result_of(row) else {
                return true;
            };
            !rows.iter().any(|other| {
                !std::ptr::eq(*other, *row)
                    && other.observed_at_unix_ns == row.observed_at_unix_ns
                    && match &other.kind {
                        ObservationKind::McpCall { result, .. } => {
                            same_mapped_result(&generic, result, false)
                        }
                        ObservationKind::Check { result, .. } => {
                            same_mapped_result(&generic, result, true)
                        }
                        _ => false,
                    }
            })
        })
        .collect()
}

fn entry_from_segment(rows_in: &[&Observation], snapshot_id: ReadSnapshot) -> Option<WorkLogEntry> {
    let rows = dedup_occurrence(rows_in);
    let first = rows.first().copied()?;
    let session_id = first.identity.session_id.clone().unwrap_or_default();

    let mcp = rows
        .iter()
        .copied()
        .find(|row| matches!(row.kind, ObservationKind::McpCall { .. }));
    let check = rows
        .iter()
        .copied()
        .find(|row| matches!(row.kind, ObservationKind::Check { .. }));
    let edit = rows.iter().copied().find(|row| {
        matches!(
            row.kind,
            ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
        )
    });
    let pull_request = rows
        .iter()
        .copied()
        .find(|row| matches!(row.kind, ObservationKind::PullRequestRaised { .. }));
    let tool = rows
        .iter()
        .copied()
        .find(|row| matches!(row.kind, ObservationKind::Tool { .. }));

    let (mut action, mut label, mut result) = (
        WorkLogAction::Diagnostic,
        String::new(),
        WorkLogResult::Unknown,
    );
    let mut target = None;
    let mut mcp_server = None;
    let mut mcp_tool = None;
    let mut check_category = None;
    let mut edit_counts = None;
    let mut result_reason = None;

    // A typed Check owns the check result vocabulary. Otherwise the terminal
    // result row decides; a merged edit/PR without a result keeps Started when
    // a generic tool started and Recorded for reported-only evidence.
    let terminal = rows
        .iter()
        .rev()
        .copied()
        .find(|row| result_of(row).is_some_and(|raw| raw != "started"));
    if let Some(row) = check {
        let raw = result_of(row).expect("check row has a result");
        result = map_result(&raw, true);
    } else if let Some(row) = terminal {
        result = map_result(&result_of(row).expect("terminal row has a result"), false);
    } else if edit.is_some() || pull_request.is_some() {
        result = if rows.iter().any(|row| is_started(row)) {
            WorkLogResult::Started
        } else {
            WorkLogResult::Recorded
        };
    } else if rows.iter().any(|row| is_started(row)) {
        result = WorkLogResult::Started;
    }

    if let Some(row) = mcp {
        action = WorkLogAction::Mcp;
        if let ObservationKind::McpCall {
            server,
            tool,
            method,
            ..
        } = &row.kind
        {
            mcp_server.clone_from(server);
            mcp_tool.clone_from(tool);
            label = match (server, tool) {
                (Some(server), Some(tool)) => format!("{server} / {tool}"),
                (Some(server), None) => format!("{server} · tool not captured"),
                (None, Some(tool)) => format!("{tool} · server not captured"),
                (None, None) => format!("MCP {} · arguments not captured", method.as_str()),
            };
        }
    } else if let Some(row) = check {
        action = WorkLogAction::Check;
        if let ObservationKind::Check {
            category,
            result: raw,
        } = &row.kind
        {
            check_category = Some(category.clone());
            target = Some(category.clone());
            label = format!("{category} · {raw}");
        }
    } else if let Some(row) = edit {
        action = WorkLogAction::FileEdit;
        match &row.kind {
            ObservationKind::FileEdit(edit) => {
                edit_counts = Some(WorkEditCounts {
                    added: u32::from(edit.added),
                    updated: u32::from(edit.updated),
                    deleted: u32::from(edit.deleted),
                    moved: u32::from(edit.moved),
                });
                label = format!(
                    "Edit · target not captured · {}",
                    edit_counts.expect("counts set above").summary()
                );
            }
            ObservationKind::FileChange(change) => {
                label = format!(
                    "Edit · {} reported target{} · target not captured",
                    change.files,
                    if change.files == 1 { "" } else { "s" }
                );
            }
            _ => unreachable!("edit rows are FileEdit or FileChange"),
        }
    } else if let Some(row) = pull_request {
        action = WorkLogAction::PullRequest;
        if let ObservationKind::PullRequestRaised { repository, number } = &row.kind {
            label = format!("Opened PR {repository}#{number}");
        }
    } else if let Some(row) = tool {
        if let ObservationKind::Tool { category, .. } = &row.kind {
            match category.as_str() {
                "shell" => {
                    action = WorkLogAction::Command;
                    label = "Command not captured".into();
                }
                "file" => {
                    action = WorkLogAction::FileOperation;
                    label = "File operation · target not captured".into();
                }
                "mcp" => {
                    action = WorkLogAction::Mcp;
                    label = "MCP call · arguments not captured".into();
                }
                other => {
                    action = WorkLogAction::Diagnostic;
                    label = format!("Tool · {other} · target not captured");
                }
            }
        }
    } else {
        // Standalone lifecycle / message / permission / delegation / PR /
        // diagnostic / session facts.
        match &first.kind {
            ObservationKind::Message { role } if role == "user" => {
                action = WorkLogAction::UserRequest;
                label = "User request · text not captured here".into();
                result = WorkLogResult::Recorded;
            }
            ObservationKind::Message { .. } => return None,
            ObservationKind::Lifecycle { state, reason_code } => {
                action = WorkLogAction::Lifecycle;
                result_reason.clone_from(reason_code);
                let (text, mapped) = match state.as_str() {
                    "running" => ("Turn started", WorkLogResult::Started),
                    "completed" => ("Turn completed", WorkLogResult::Completed),
                    "failed" => ("Turn failed", WorkLogResult::Failed),
                    "interrupted" => ("Turn interrupted", WorkLogResult::Interrupted),
                    "paused" => ("Turn paused", WorkLogResult::Recorded),
                    _ => ("Lifecycle", WorkLogResult::Unknown),
                };
                result = mapped;
                label = match reason_code {
                    Some(reason) => format!("{text} · {reason}"),
                    None => text.into(),
                };
            }
            ObservationKind::SessionStarted => {
                action = WorkLogAction::Lifecycle;
                label = "Session started".into();
                result = WorkLogResult::Recorded;
            }
            ObservationKind::SessionEnded => {
                action = WorkLogAction::Lifecycle;
                label = "Session ended".into();
                result = WorkLogResult::Recorded;
            }
            ObservationKind::PermissionDecision(decision) => {
                use agenturm_kernel::permission::PermissionDecisionKind;
                action = WorkLogAction::Permission;
                let allowed = decision.decision == PermissionDecisionKind::Allowed;
                result = if allowed {
                    WorkLogResult::Recorded
                } else {
                    WorkLogResult::Denied
                };
                label = super::permissions::presentation(first, decision).work_log_label();
            }
            ObservationKind::NativeRequest(request) => {
                use agenturm_kernel::native_review::NativeRequestState;
                action = WorkLogAction::Permission;
                result = if request.state == NativeRequestState::Requested {
                    WorkLogResult::Started
                } else {
                    WorkLogResult::Recorded
                };
                label = if request.state == NativeRequestState::Requested {
                    format!("Approval requested · {}", request.request_kind.as_str())
                } else {
                    format!(
                        "{} · {}",
                        request.request_kind.as_str(),
                        request.state.as_str()
                    )
                };
            }
            ObservationKind::WorkerSpawn(_) => {
                action = WorkLogAction::Delegation;
                label = "Child worker declared".into();
                result = WorkLogResult::Recorded;
            }
            ObservationKind::WorkerLaunch(_) => {
                action = WorkLogAction::Delegation;
                label = "Child worker launched".into();
                result = WorkLogResult::Recorded;
            }
            ObservationKind::PullRequestRaised { repository, number } => {
                action = WorkLogAction::PullRequest;
                label = format!("Opened PR {repository}#{number}");
                result = WorkLogResult::Recorded;
            }
            ObservationKind::Diagnostic { code, severity } => {
                action = WorkLogAction::Diagnostic;
                result = match severity.as_str() {
                    "error" => WorkLogResult::Failed,
                    "warning" => WorkLogResult::Recorded,
                    _ => WorkLogResult::Unknown,
                };
                label = format!("{code} · {severity}");
            }
            ObservationKind::Activity { category } => {
                action = WorkLogAction::Diagnostic;
                label = category.replace('_', " ");
                if let Some(first) = label.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                result = WorkLogResult::Recorded;
            }
            _ => return None,
        }
    }

    if label.is_empty() {
        return None;
    }

    let detail = rows.iter().rev().find_map(|row| operation_detail(row));
    let result_position = terminal
        .filter(|row| !std::ptr::eq(*row, first))
        .map(|row| position(row, snapshot_id));

    Some(WorkLogEntry {
        id: WorkLogEntryId {
            source_id: first.harness_id.as_str().to_owned(),
            session_id,
            worker_id: first.identity.worker_id.clone(),
            turn_id: first.identity.turn_id.clone(),
            operation_id: first.identity.operation_id.clone(),
            invocation: position(first, snapshot_id),
            result: result_position,
        },
        observed_at_unix_ns: first.observed_at_unix_ns,
        actor: WorkActor::from_worker(first.identity.worker_id.as_deref()),
        action,
        result,
        label,
        target,
        command: None,
        directory: None,
        exit_code: None,
        mcp_server,
        mcp_tool,
        check_category,
        edit_counts,
        result_reason,
        detail,
    })
}

/// Render a projected page as the Activity evidence table. Details are
/// metadata only: private command/output/diff content is loaded lazily
/// through the existing grant reveal for the selected operation, never
/// while listing rows.
pub(crate) fn evidence_table(page: &WorkLogPage, exact_agent: bool) -> EvidenceTable {
    let mut table = WORK_LOG.table(
        page.entries
            .iter()
            .map(|entry| EvidenceRow {
                cells: vec![
                    agenturm_ui::work_log::clock_label(entry.observed_at_unix_ns),
                    if exact_agent {
                        entry.actor.label().to_owned()
                    } else {
                        format!(
                            "{} · {}",
                            provider_label(&entry.id.source_id),
                            entry.actor.label()
                        )
                    },
                    action_label(entry),
                    entry.result.label().to_owned(),
                ],
                details: entry_details(entry),
            })
            .collect(),
    );
    table.work_log = page.entries.clone();
    for (index, entry) in page.entries.iter().enumerate() {
        if entry.action == WorkLogAction::Permission
            && entry.label.starts_with("Approval requested")
        {
            table.native_request_rows.insert(index);
        }
    }
    let mut context = Vec::new();
    if !exact_agent {
        context.push(metric("Scope", "All agents · s opens this agent’s log"));
    }
    if page.coverage.partial {
        context.push(metric("Coverage", "Earlier activity may be missing"));
    }
    table.context = context;
    table
}

fn action_label(entry: &WorkLogEntry) -> String {
    match entry.action {
        WorkLogAction::UserRequest => "User request".into(),
        WorkLogAction::Command => "Shell command".into(),
        WorkLogAction::FileOperation => "File operation".into(),
        WorkLogAction::FileEdit => entry.edit_counts.map_or_else(
            || {
                entry
                    .label
                    .trim_end_matches(" · target not captured")
                    .into()
            },
            |counts| format!("Edit · {}", counts.summary()),
        ),
        WorkLogAction::Check => entry
            .check_category
            .as_ref()
            .map_or_else(|| "Check".into(), |category| format!("Check · {category}")),
        _ => entry.label.clone(),
    }
}

fn entry_details(entry: &WorkLogEntry) -> Vec<MetricRow> {
    let mut details = vec![
        metric("Action", action_label(entry)),
        metric("Result", entry.result.label()),
    ];
    if let Some(reason) = &entry.result_reason {
        details.push(metric("Reason", reason.clone()));
    }
    match entry.action {
        WorkLogAction::UserRequest => details.push(metric("Prompt", "P opens prompt history")),
        WorkLogAction::FileOperation => {
            details.push(metric("Target", "Path not recorded"));
        }
        WorkLogAction::FileEdit => {
            details.push(metric("Target", "Not captured in retained metadata"));
            details.push(metric("Verification", "Disk contents not checked"));
        }
        WorkLogAction::Command => {
            details.push(metric("Missing", "Command text, directory and exit code"));
        }
        WorkLogAction::Check => {}
        WorkLogAction::Mcp => {
            details.push(metric(
                "Server",
                entry
                    .mcp_server
                    .clone()
                    .unwrap_or_else(|| "Not captured".into()),
            ));
            details.push(metric(
                "Tool",
                entry
                    .mcp_tool
                    .clone()
                    .unwrap_or_else(|| "Not captured".into()),
            ));
            details.push(metric("Arguments", "Not captured"));
        }
        WorkLogAction::Permission => details.push(metric(
            "Note",
            "A recorded decision does not prove a grant is still active",
        )),
        WorkLogAction::Delegation => details.push(metric(
            "Worker",
            "Declared by the harness · exact ids are references (#)",
        )),
        WorkLogAction::PullRequest => {
            details.push(metric("State", "Recorded from typed evidence"));
        }
        WorkLogAction::Lifecycle => {
            details.push(metric(
                "Recorded at",
                timestamp_at(entry.observed_at_unix_ns),
            ));
        }
        WorkLogAction::Diagnostic => {}
    }
    if let Some(detail) = &entry.detail {
        details.push(metric(
            "Private detail",
            match detail.kind {
                agenturm_ui::OperationDetailKind::Command => "C command · grant required",
                agenturm_ui::OperationDetailKind::Edit => "e edit · grant required",
                agenturm_ui::OperationDetailKind::Mcp => "M MCP · grant required",
            },
        ));
    } else if matches!(entry.action, WorkLogAction::Command) {
        details.push(metric(
            "Private detail",
            "Command detail unavailable for this source",
        ));
    }
    details
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{ExtensionId, McpMethod, ObservationIdentity};

    fn row(
        sequence: u64,
        kind: ObservationKind,
        worker: Option<&str>,
        turn: Option<&str>,
        operation: Option<&str>,
    ) -> Observation {
        let mut identity = ObservationIdentity::session("session-a");
        identity.worker_id = worker.map(str::to_owned);
        identity.turn_id = turn.map(str::to_owned);
        identity.operation_id = operation.map(str::to_owned);
        Observation {
            harness_id: ExtensionId::parse("harness.codex").unwrap(),
            event_id: format!("event-{sequence}"),
            revision: 0,
            identity,
            observed_at_unix_ns: sequence * 1_000_000_000,
            kind,
        }
    }

    fn page(rows: &[Observation]) -> WorkLogPage {
        let refs: Vec<&Observation> = rows.iter().collect();
        project_session(
            &refs,
            WorkAgent::new("harness.codex", "session-a"),
            ReadSnapshot::default(),
            false,
        )
    }

    fn lifecycle_row(
        sequence: u64,
        state: &str,
        reason: Option<&str>,
        worker: Option<&str>,
        turn: Option<&str>,
    ) -> Observation {
        row(
            sequence,
            ObservationKind::Lifecycle {
                state: state.into(),
                reason_code: reason.map(str::to_owned),
            },
            worker,
            turn,
            None,
        )
    }

    fn tool_row(
        sequence: u64,
        category: &str,
        result: &str,
        worker: Option<&str>,
        turn: Option<&str>,
        operation: Option<&str>,
    ) -> Observation {
        row(
            sequence,
            ObservationKind::Tool {
                category: category.into(),
                result: result.into(),
            },
            worker,
            turn,
            operation,
        )
    }

    #[test]
    fn permission_fingerprint_and_label_redact_worker_capability_and_target() {
        use agenturm_kernel::permission::{
            PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
        };
        const SECRET: &str = "private-worker-command-output";
        let decision = ObservationKind::PermissionDecision(PermissionDecision {
            request_id: None,
            decision: PermissionDecisionKind::Allowed,
            capability: SECRET.into(),
            target: format!("./{SECRET}/"),
            scope: PermissionScope::Once,
            origin: PermissionOrigin::User,
        });
        let worker = row(1, decision.clone(), Some("worker-a"), Some("turn-1"), None);
        let main = row(2, decision, None, Some("turn-1"), None);

        let worker_key = standalone_fingerprint(&worker).unwrap();
        assert_eq!(worker_key, "permission:allowed:once");
        assert!(!worker_key.contains(SECRET));
        let main_key = standalone_fingerprint(&main).unwrap();
        assert!(main_key.contains(SECRET));
        assert!(main_key.contains(&format!("./{SECRET}/")));

        let worker_page = page(&[worker]);
        assert_eq!(worker_page.entries[0].label, "Permission allowed · once");
        assert!(!worker_page.entries[0].label.contains(SECRET));
        let main_page = page(&[main]);
        assert_eq!(
            main_page.entries[0].label,
            format!("Permission allowed · {SECRET} · ./{SECRET}/")
        );
    }

    #[test]
    fn metrics_usage_and_host_never_appear_and_shell_start_finish_is_one_row() {
        let rows = vec![
            row(
                1,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "started".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            row(
                2,
                ObservationKind::Usage {
                    input_tokens: Some(10),
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    total_tokens: Some(10),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            row(
                3,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            row(
                4,
                ObservationKind::MetricPoint(agenturm_kernel::MetricPoint {
                    series: agenturm_kernel::metric::MetricSeries {
                        id: "series-1".into(),
                        name: "requests".into(),
                        unit: "1".into(),
                        service: None,
                        scope: None,
                        kind: agenturm_kernel::metric::MetricKind::Sum,
                        temporality: agenturm_kernel::metric::MetricTemporality::Cumulative,
                        monotonic: Some(true),
                    },
                    start_unix_ns: None,
                    flags: 0,
                    data: agenturm_kernel::metric::MetricData::Sum { value: None },
                    exemplars: Vec::new(),
                }),
                None,
                Some("turn-1"),
                None,
            ),
        ];
        let page = page(&rows);
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].action, WorkLogAction::Command);
        assert_eq!(page.entries[0].result, WorkLogResult::Succeeded);
        assert_eq!(page.entries[0].label, "Command not captured");
        assert!(page.entries[0].id.result.is_some());
    }

    #[test]
    fn host_samples_never_appear_in_work_log_or_page_debug() {
        use agenturm_kernel::{HostProcess, HostRuntime, HostSample};
        const BOOT_ID: &str = "12345678-1234-1234-1234-123456789abc";
        const HOSTNAME: &str = "privacy-host";
        const CWD_BASENAME: &str = "privacy-project";
        let sample = HostSample {
            boot_id: BOOT_ID.into(),
            hostname: Some(HOSTNAME.into()),
            platform: None,
            clock_ticks_per_second: None,
            cpu: None,
            load_1m_milli: None,
            load_5m_milli: None,
            load_15m_milli: None,
            memory_total_bytes: None,
            memory_available_bytes: None,
            disk_free_bytes: None,
            disk_total_bytes: None,
            processes: vec![HostProcess {
                pid: 42,
                parent_pid: Some(1),
                start_ticks: 10,
                runtime: HostRuntime::Codex,
                state: None,
                resident_bytes: Some(4096),
                user_ticks: None,
                system_ticks: None,
                working_directory_name: Some(CWD_BASENAME.into()),
            }],
            processes_partial: false,
        };
        assert!(sample.is_valid());
        let mut host_row = row(
            1,
            ObservationKind::HostSample(sample),
            Some("worker-a"),
            Some("turn-1"),
            None,
        );
        host_row.harness_id = ExtensionId::parse("host.privacy").unwrap();
        host_row.identity = ObservationIdentity::source();

        let page = page(&[host_row]);
        assert!(page.entries.is_empty());
        let debug = format!("{page:?}");
        for sensitive in [BOOT_ID, HOSTNAME, CWD_BASENAME] {
            assert!(!debug.contains(sensitive), "work log leaked {sensitive}");
        }
    }

    #[test]
    fn unfinished_shell_stays_started_and_failed_exit_is_honest() {
        let started = page(&[row(
            1,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "started".into(),
            },
            None,
            Some("turn-1"),
            Some("call-1"),
        )]);
        assert_eq!(started.entries[0].result, WorkLogResult::Started);

        let failed = page(&[
            row(
                1,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "started".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            row(
                2,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "failed".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
        ]);
        assert_eq!(failed.entries.len(), 1);
        assert_eq!(failed.entries[0].result, WorkLogResult::Failed);
        assert_eq!(failed.entries[0].exit_code, None);
        let details = super::entry_details(&failed.entries[0]);
        assert!(
            details
                .iter()
                .any(|d| d.label == "Missing" && d.value.contains("exit code"))
        );
    }

    #[test]
    fn reused_operation_ids_stay_separate_across_turns_and_workers() {
        let rows = vec![
            row(
                1,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            row(
                2,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "failed".into(),
                },
                None,
                Some("turn-2"),
                Some("call-1"),
            ),
            row(
                3,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                },
                Some("worker-b"),
                Some("turn-1"),
                Some("call-1"),
            ),
            // Turnless result must not inherit a visible turn.
            row(
                4,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "failed".into(),
                },
                None,
                None,
                Some("call-1"),
            ),
        ];
        let page = page(&rows);
        assert_eq!(page.entries.len(), 4);
        assert_eq!(page.coverage.known_workers.len(), 2);
        let turnless = page
            .entries
            .iter()
            .find(|e| e.id.operation_id.as_deref() == Some("call-1") && e.id.turn_id.is_none())
            .expect("turnless entry stays turnless");
        assert_eq!(turnless.result, WorkLogResult::Failed);
        let worker = page
            .entries
            .iter()
            .find(|e| e.id.worker_id.as_deref() == Some("worker-b"))
            .expect("worker entry attributed");
        assert_eq!(worker.actor.label(), "Worker");
    }

    #[test]
    fn retry_cycles_remain_separate_attempts() {
        let rows = vec![
            row(
                1,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "started".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            row(
                2,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "failed".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            row(
                3,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "started".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            row(
                4,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
        ];
        let page = page(&rows);
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].result, WorkLogResult::Failed);
        assert_eq!(page.entries[1].result, WorkLogResult::Succeeded);
    }

    #[test]
    fn generic_and_typed_mcp_facts_from_one_occurrence_merge() {
        let mut typed = row(
            1,
            ObservationKind::McpCall {
                server: Some("github".into()),
                tool: Some("search_code".into()),
                method: McpMethod::ToolsCall,
                duration_ns: None,
                result: "failed".into(),
            },
            None,
            Some("turn-1"),
            Some("call-1"),
        );
        // Same native occurrence timestamp/result, distinct retained events.
        typed.event_id = "event-1-typed".into();
        let rows = vec![
            row(
                1,
                ObservationKind::Tool {
                    category: "mcp".into(),
                    result: "failed".into(),
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            typed,
        ];
        let page = page(&rows);
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].action, WorkLogAction::Mcp);
        assert_eq!(page.entries[0].label, "github / search_code");
        assert_eq!(page.entries[0].mcp_server.as_deref(), Some("github"));
    }

    #[test]
    fn generic_file_success_never_invents_a_path_or_edit() {
        let rows = vec![row(
            1,
            ObservationKind::Tool {
                category: "file".into(),
                result: "succeeded".into(),
            },
            None,
            Some("turn-1"),
            Some("call-1"),
        )];
        let page = page(&rows);
        assert_eq!(page.entries[0].action, WorkLogAction::FileOperation);
        assert_eq!(
            page.entries[0].label,
            "File operation · target not captured"
        );
        assert_eq!(page.entries[0].target, None);
    }

    #[test]
    fn failed_check_does_not_fail_the_turn_and_correction_cannot_reverse() {
        let mut failed_check = row(
            1,
            ObservationKind::Check {
                category: "cargo test".into(),
                result: "failed".into(),
            },
            None,
            Some("turn-1"),
            Some("check-1"),
        );
        failed_check.event_id = "shared-event".into();
        let mut correction = failed_check.clone();
        correction.observed_at_unix_ns = 2_000_000_000;
        correction.revision = 1;
        correction.kind = ObservationKind::Check {
            category: "cargo test".into(),
            result: "passed".into(),
        };
        let rows = vec![
            failed_check,
            correction,
            row(
                3,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
                None,
                Some("turn-1"),
                None,
            ),
        ];
        let page = page(&rows);
        let check = page
            .entries
            .iter()
            .find(|e| e.action == WorkLogAction::Check)
            .expect("check entry");
        assert_eq!(check.result, WorkLogResult::Passed);
        let lifecycle = page
            .entries
            .iter()
            .find(|e| e.action == WorkLogAction::Lifecycle)
            .expect("lifecycle entry");
        assert_eq!(lifecycle.result, WorkLogResult::Completed);
        assert_eq!(lifecycle.label, "Turn completed");
    }

    #[test]
    fn codex_shell_segment_links_the_invocation_command_detail() {
        let mut invocation = row(
            1,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "succeeded".into(),
            },
            None,
            Some("turn-1"),
            Some("call-1"),
        );
        invocation.event_id = "codex:generation:12:tool".into();
        let mut result_row = invocation.clone();
        result_row.event_id = "codex:generation:12:tool-result".into();
        result_row.observed_at_unix_ns = 2_000_000_000;
        let page = page(&[invocation, result_row]);
        assert_eq!(page.entries.len(), 1);
        let detail = page.entries[0]
            .detail
            .as_ref()
            .expect("codex invocation links command detail");
        assert_eq!(detail.kind, agenturm_ui::OperationDetailKind::Command);
        assert_eq!(detail.event_id, "codex:generation:12:tool");
        assert_eq!(page.entries[0].id.invocation.event_id, detail.event_id);
        // Metadata still honestly names what retained rows did not capture.
        let details = super::entry_details(&page.entries[0]);
        assert!(
            details
                .iter()
                .any(|d| d.label == "Missing" && d.value.contains("directory"))
        );
        assert!(
            details
                .iter()
                .any(|d| d.label == "Private detail" && d.value.contains("C command"))
        );
    }

    #[test]
    fn chronological_order_and_user_boundary() {
        let rows = vec![
            row(
                2,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
                None,
                Some("turn-1"),
                None,
            ),
            row(
                1,
                ObservationKind::Message {
                    role: "user".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
        ];
        let page = page(&rows);
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].action, WorkLogAction::UserRequest);
        assert!(page.entries[0].turn_boundary());
        assert_eq!(page.entries[1].label, "Turn completed");
    }

    #[test]
    fn v2_g05_running() {
        let rows = vec![
            lifecycle_row(1, "running", None, None, Some("turn-1")),
            lifecycle_row(2, "running", None, None, Some("turn-1")),
            tool_row(3, "shell", "started", None, Some("turn-1"), Some("call-1")),
            lifecycle_row(4, "running", None, None, Some("turn-1")),
            tool_row(
                5,
                "shell",
                "succeeded",
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            lifecycle_row(6, "completed", None, None, Some("turn-1")),
        ];
        let projected = page(&rows);
        let starts: Vec<_> = projected
            .entries
            .iter()
            .filter(|entry| {
                entry.action == WorkLogAction::Lifecycle && entry.result == WorkLogResult::Started
            })
            .collect();
        assert_eq!(
            starts.len(),
            1,
            "three progress signals in one confirmed turn yield at most one start: {:?}",
            projected
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        assert_eq!(starts[0].label, "Turn started");
        assert_eq!(
            projected
                .entries
                .iter()
                .map(|entry| entry.label.as_str())
                .collect::<Vec<_>>(),
            ["Turn started", "Command not captured", "Turn completed"]
        );

        // The workspace timeline uses the same reducer and collapse rule.
        let refs: Vec<&Observation> = rows.iter().collect();
        let workspace = project_workspace(&refs, ReadSnapshot::default(), false);
        assert_eq!(
            workspace
                .entries
                .iter()
                .filter(|entry| entry.label == "Turn started")
                .count(),
            1
        );
        assert_eq!(
            workspace
                .entries
                .iter()
                .filter(|entry| entry.label == "Command not captured")
                .count(),
            1
        );

        // Negative control: turnless running rows are never grouped into a
        // confirmed turn, never claim a start, and are not silently dropped.
        let turnless = vec![
            lifecycle_row(10, "running", None, None, None),
            lifecycle_row(11, "running", None, None, None),
        ];
        let turnless_page = page(&turnless);
        assert_eq!(turnless_page.entries.len(), 2);
        for entry in &turnless_page.entries {
            assert_eq!(entry.label, "Turn running");
            assert_eq!(entry.result, WorkLogResult::Recorded);
            assert_ne!(entry.result, WorkLogResult::Started);
            assert!(!entry.copy_text(false).contains("Turn started"));
        }
    }

    #[test]
    fn v2_g05_tool() {
        let rows = vec![
            tool_row(
                1,
                "shell",
                "started",
                Some("worker-a"),
                Some("turn-1"),
                Some("call-1"),
            ),
            tool_row(
                2,
                "shell",
                "succeeded",
                Some("worker-a"),
                Some("turn-1"),
                Some("call-1"),
            ),
        ];
        let projected = page(&rows);
        assert_eq!(projected.entries.len(), 1);
        let entry = &projected.entries[0];
        assert_eq!(entry.action, WorkLogAction::Command);
        assert_eq!(entry.result, WorkLogResult::Succeeded);
        assert_eq!(entry.label, "Command not captured");
        assert_eq!(entry.id.worker_id.as_deref(), Some("worker-a"));
        assert_eq!(entry.id.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(entry.id.operation_id.as_deref(), Some("call-1"));
        assert_eq!(entry.id.invocation.event_id, "event-1");
        assert_eq!(
            entry
                .id
                .result
                .as_ref()
                .map(|position| position.event_id.as_str()),
            Some("event-2")
        );
        let table = evidence_table(&projected, true);
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.rows[0].cells[2], "Shell command");
        assert_eq!(table.rows[0].cells[3], "Succeeded");

        // Negative control: a proven start without a finish stays Started.
        let start_only = page(&rows[..1]);
        assert_eq!(start_only.entries.len(), 1);
        assert_eq!(start_only.entries[0].result, WorkLogResult::Started);
        assert!(start_only.entries[0].id.result.is_none());
    }

    #[test]
    fn v2_g05_unbound() {
        let rows = vec![
            lifecycle_row(1, "running", None, None, Some("turn-1")),
            tool_row(
                2,
                "shell",
                "started",
                None,
                Some("turn-1"),
                Some("call-start"),
            ),
            tool_row(
                3,
                "shell",
                "succeeded",
                None,
                Some("turn-1"),
                Some("call-start"),
            ),
            tool_row(4, "shell", "failed", None, None, Some("call-orphan")),
            tool_row(
                5,
                "shell",
                "succeeded",
                None,
                Some("turn-2"),
                Some("call-start"),
            ),
        ];
        let projected = page(&rows);
        assert_eq!(projected.entries.len(), 4);
        let orphan = projected
            .entries
            .iter()
            .find(|entry| entry.id.operation_id.as_deref() == Some("call-orphan"))
            .expect("standalone unbound result remains visible");
        assert_eq!(orphan.id.turn_id, None);
        assert_eq!(orphan.id.worker_id, None);
        assert_eq!(orphan.result, WorkLogResult::Failed);
        assert!(orphan.id.result.is_none());

        let other_turn = projected
            .entries
            .iter()
            .find(|entry| {
                entry.id.operation_id.as_deref() == Some("call-start")
                    && entry.id.turn_id.as_deref() == Some("turn-2")
            })
            .expect("result in another turn is not paired with turn-1 start");
        assert_eq!(other_turn.result, WorkLogResult::Succeeded);
        assert!(other_turn.id.result.is_none());

        let paired = projected
            .entries
            .iter()
            .find(|entry| {
                entry.id.operation_id.as_deref() == Some("call-start")
                    && entry.id.turn_id.as_deref() == Some("turn-1")
            })
            .expect("matching start and finish pair once");
        assert_eq!(paired.result, WorkLogResult::Succeeded);
        assert_eq!(
            paired
                .id
                .result
                .as_ref()
                .map(|position| position.event_id.as_str()),
            Some("event-3")
        );

        // A result of a different operation kind cannot bind to the command
        // start; both admitted facts remain visible with their real kinds.
        let mixed = vec![
            tool_row(
                10,
                "shell",
                "started",
                None,
                Some("turn-1"),
                Some("call-mixed"),
            ),
            tool_row(
                11,
                "file",
                "succeeded",
                None,
                Some("turn-1"),
                Some("call-mixed"),
            ),
        ];
        let mixed_page = page(&mixed);
        assert_eq!(
            mixed_page.entries.len(),
            2,
            "unbound result is not swallowed: {:?}",
            mixed_page
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        assert!(mixed_page.entries.iter().any(|entry| {
            entry.action == WorkLogAction::Command && entry.result == WorkLogResult::Started
        }));
        assert!(mixed_page.entries.iter().any(|entry| {
            entry.action == WorkLogAction::FileOperation
                && entry.label == "File operation · target not captured"
                && entry.result == WorkLogResult::Succeeded
        }));
    }

    #[test]
    fn v2_g05_reuse() {
        let rows = vec![
            tool_row(
                1,
                "shell",
                "started",
                Some("worker-a"),
                Some("turn-1"),
                Some("call-reuse"),
            ),
            tool_row(
                2,
                "shell",
                "failed",
                Some("worker-a"),
                Some("turn-1"),
                Some("call-reuse"),
            ),
            tool_row(
                3,
                "shell",
                "started",
                Some("worker-a"),
                Some("turn-1"),
                Some("call-reuse"),
            ),
            tool_row(
                4,
                "shell",
                "succeeded",
                Some("worker-a"),
                Some("turn-1"),
                Some("call-reuse"),
            ),
            tool_row(
                5,
                "shell",
                "started",
                Some("worker-b"),
                Some("turn-1"),
                Some("call-reuse"),
            ),
            tool_row(
                6,
                "shell",
                "succeeded",
                Some("worker-b"),
                Some("turn-1"),
                Some("call-reuse"),
            ),
            tool_row(
                7,
                "shell",
                "started",
                None,
                Some("turn-2"),
                Some("call-reuse"),
            ),
            tool_row(
                8,
                "shell",
                "started",
                None,
                Some("turn-2"),
                Some("call-reuse"),
            ),
        ];
        let projected = page(&rows);
        assert_eq!(projected.entries.len(), 5);
        let worker_a: Vec<_> = projected
            .entries
            .iter()
            .filter(|entry| entry.id.worker_id.as_deref() == Some("worker-a"))
            .map(|entry| entry.result)
            .collect();
        assert_eq!(
            worker_a,
            [WorkLogResult::Failed, WorkLogResult::Succeeded],
            "retry cycles keep the failed attempt and the successful retry separate"
        );
        let worker_b: Vec<_> = projected
            .entries
            .iter()
            .filter(|entry| entry.id.worker_id.as_deref() == Some("worker-b"))
            .map(|entry| entry.result)
            .collect();
        assert_eq!(worker_b, [WorkLogResult::Succeeded]);
        let main_turn_2: Vec<_> = projected
            .entries
            .iter()
            .filter(|entry| entry.id.turn_id.as_deref() == Some("turn-2"))
            .map(|entry| entry.result)
            .collect();
        assert_eq!(
            main_turn_2,
            [WorkLogResult::Started, WorkLogResult::Started],
            "reused operation IDs split into proven start cycles"
        );
        assert_eq!(
            projected.coverage.known_workers,
            [Some("worker-a".into()), Some("worker-b".into()), None]
        );
        let table = evidence_table(&projected, true);
        assert!(table.rows.iter().all(|row| {
            !row.cells
                .iter()
                .any(|cell| cell.contains("worker-a") || cell.contains("worker-b"))
        }));

        // Workspace projection keeps colliding operation/session IDs separate
        // by exact source identity.
        let mut other_source = tool_row(
            9,
            "shell",
            "started",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-reuse"),
        );
        other_source.harness_id = ExtensionId::parse("harness.pi").unwrap();
        let mut all: Vec<&Observation> = rows.iter().collect();
        all.push(&other_source);
        let workspace = project_workspace(&all, ReadSnapshot::default(), false);
        assert_eq!(
            workspace
                .entries
                .iter()
                .filter(|entry| {
                    entry.id.source_id == "harness.codex"
                        && entry.id.operation_id.as_deref() == Some("call-reuse")
                })
                .count(),
            5
        );
        assert_eq!(
            workspace
                .entries
                .iter()
                .filter(|entry| entry.id.source_id == "harness.pi")
                .count(),
            1
        );
    }

    #[test]
    fn v2_g05_page() {
        let rows = [
            lifecycle_row(1, "running", None, None, Some("turn-1")),
            lifecycle_row(2, "running", None, None, Some("turn-1")),
            tool_row(
                3,
                "shell",
                "failed",
                None,
                Some("turn-1"),
                Some("call-result-only"),
            ),
        ];
        let refs: Vec<&Observation> = rows.iter().collect();
        let partial = project_session(
            &refs,
            WorkAgent::new("harness.codex", "session-a"),
            ReadSnapshot::default(),
            true,
        );
        assert!(
            !partial.entries.iter().any(|entry| {
                entry.label == "Turn started"
                    || (entry.action == WorkLogAction::Lifecycle
                        && entry.result == WorkLogResult::Started)
            }),
            "truncated page must not invent a start: {:?}",
            partial
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        let progress: Vec<_> = partial
            .entries
            .iter()
            .filter(|entry| entry.action == WorkLogAction::Lifecycle)
            .collect();
        assert_eq!(progress.len(), 1);
        assert_eq!(progress[0].label, "Turn running");
        assert_eq!(progress[0].result, WorkLogResult::Recorded);
        let results: Vec<_> = partial
            .entries
            .iter()
            .filter(|entry| entry.id.operation_id.as_deref() == Some("call-result-only"))
            .collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].result, WorkLogResult::Failed);
        assert_eq!(results[0].id.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(partial.entries.len(), 2);
        assert!(partial.coverage.partial);
        let older = partial
            .older
            .as_ref()
            .expect("truncated page keeps the continuation cursor");
        assert_eq!(older.event_id, "event-1");
        assert_eq!(older.revision, 0);
        assert!(partial.newer.is_none());

        // Positive control: the complete page proves the initial start while
        // still keeping the result-only operation evidence.
        let complete = project_session(
            &refs,
            WorkAgent::new("harness.codex", "session-a"),
            ReadSnapshot::default(),
            false,
        );
        assert_eq!(
            complete
                .entries
                .iter()
                .filter(|entry| entry.label == "Turn started")
                .count(),
            1
        );
        assert_eq!(
            complete
                .entries
                .iter()
                .filter(|entry| entry.label == "Turn running")
                .count(),
            0
        );
        assert!(complete.older.is_none());
        assert_eq!(
            complete
                .entries
                .iter()
                .filter(|entry| entry.id.operation_id.as_deref() == Some("call-result-only"))
                .count(),
            1
        );

        // Negative control: turnless running rows on a truncated page also
        // remain non-start progress; no label/result/literal invented start.
        let turnless_rows = [
            lifecycle_row(10, "running", None, None, None),
            lifecycle_row(11, "running", None, None, None),
        ];
        let turnless_refs: Vec<&Observation> = turnless_rows.iter().collect();
        let turnless_partial = project_session(
            &turnless_refs,
            WorkAgent::new("harness.codex", "session-a"),
            ReadSnapshot::default(),
            true,
        );
        assert_eq!(turnless_partial.entries.len(), 2);
        for entry in &turnless_partial.entries {
            assert_eq!(entry.label, "Turn running");
            assert_eq!(entry.result, WorkLogResult::Recorded);
            assert_ne!(entry.result, WorkLogResult::Started);
            assert!(!entry.label.to_ascii_lowercase().contains("started"));
            assert!(!entry.copy_text(false).contains("Turn started"));
        }
        let turnless_table = evidence_table(&turnless_partial, true);
        assert!(turnless_table.rows.iter().all(|row| {
            row.cells
                .iter()
                .all(|cell| !cell.contains("Turn started") && !cell.contains("Started"))
        }));

        // Selection identity stays stable when a result arrives for the
        // selected start and when the read snapshot advances.
        let start_only = page(&[tool_row(
            20,
            "shell",
            "started",
            None,
            Some("turn-1"),
            Some("call-live"),
        )]);
        let finished = page(&[
            tool_row(
                20,
                "shell",
                "started",
                None,
                Some("turn-1"),
                Some("call-live"),
            ),
            tool_row(
                21,
                "shell",
                "succeeded",
                None,
                Some("turn-1"),
                Some("call-live"),
            ),
        ]);
        assert_eq!(start_only.entries.len(), 1);
        assert_eq!(finished.entries.len(), 1);
        assert_eq!(
            start_only.entries[0].id, finished.entries[0].id,
            "selection identity stays stable across a start to finish update"
        );

        let result_row = tool_row(
            3,
            "shell",
            "failed",
            None,
            Some("turn-1"),
            Some("call-result-only"),
        );
        let first = project_session(
            &[&result_row],
            WorkAgent::new("harness.codex", "session-a"),
            ReadSnapshot::from(1),
            true,
        );
        let next = project_session(
            &[&result_row],
            WorkAgent::new("harness.codex", "session-a"),
            ReadSnapshot::from(2),
            true,
        );
        assert_eq!(first.entries.len(), 1);
        assert_eq!(next.entries.len(), 1);
        assert_eq!(
            first.entries[0].id, next.entries[0].id,
            "selection identity is independent of the read snapshot watermark"
        );
    }

    #[test]
    fn v2_g05_refs() {
        let rows = vec![
            lifecycle_row(1, "running", None, Some("worker-a"), Some("turn-1")),
            lifecycle_row(2, "running", None, Some("worker-a"), Some("turn-1")),
            tool_row(
                3,
                "shell",
                "started",
                Some("worker-a"),
                Some("turn-1"),
                Some("call-secret"),
            ),
            tool_row(
                4,
                "shell",
                "succeeded",
                Some("worker-a"),
                Some("turn-1"),
                Some("call-secret"),
            ),
            lifecycle_row(5, "completed", None, Some("worker-a"), Some("turn-1")),
        ];
        let projected = page(&rows);
        assert_eq!(
            projected
                .entries
                .iter()
                .map(|entry| entry.label.as_str())
                .collect::<Vec<_>>(),
            ["Turn started", "Command not captured", "Turn completed"]
        );
        let table = evidence_table(&projected, true);
        assert_eq!(table.rows.len(), 3);
        let exact = [
            "worker-a",
            "turn-1",
            "call-secret",
            "event-1",
            "event-2",
            "event-3",
            "event-4",
            "event-5",
        ];
        for row in &table.rows {
            for cell in &row.cells {
                for needle in exact {
                    assert!(
                        !cell.contains(needle),
                        "ordinary cell leaked {needle}: {cell}"
                    );
                }
            }
            for detail in &row.details {
                for needle in exact {
                    assert!(
                        !detail.label.contains(needle) && !detail.value.contains(needle),
                        "ordinary detail leaked {needle}: {detail:?}"
                    );
                }
            }
        }
        for context in &table.context {
            for needle in exact {
                assert!(
                    !context.label.contains(needle) && !context.value.contains(needle),
                    "context leaked {needle}: {context:?}"
                );
            }
        }

        let command = projected
            .entries
            .iter()
            .find(|entry| entry.action == WorkLogAction::Command)
            .expect("command entry");
        let references = command.reference_lines();
        for expected in [
            "Source  harness.codex",
            "Session  session-a",
            "Worker  worker-a",
            "Turn  turn-1",
            "Operation  call-secret",
            "Invocation  event-3 · revision 0",
            "Result event  event-4 · revision 0",
        ] {
            assert!(
                references.iter().any(|line| line == expected),
                "missing {expected:?} in {references:?}"
            );
        }
        let plain = command.copy_text(false);
        assert!(
            !plain.contains("event-3")
                && !plain.contains("call-secret")
                && !plain.contains("worker-a")
        );
        let detailed = command.copy_text(true);
        assert!(detailed.contains("Operation  call-secret"));
        assert!(detailed.contains("Result event  event-4 · revision 0"));

        let started = projected
            .entries
            .iter()
            .find(|entry| entry.label == "Turn started")
            .expect("turn start");
        assert!(
            started
                .reference_lines()
                .iter()
                .any(|line| line == "Invocation  event-1 · revision 0")
        );
        let completed = projected
            .entries
            .iter()
            .find(|entry| entry.label == "Turn completed")
            .expect("turn completion");
        assert!(
            completed
                .reference_lines()
                .iter()
                .any(|line| line == "Invocation  event-5 · revision 0")
        );
    }

    #[test]
    fn v2_g05_transitions() {
        let rows = vec![
            lifecycle_row(1, "running", None, None, Some("turn-1")),
            lifecycle_row(2, "running", None, None, Some("turn-1")),
            lifecycle_row(3, "paused", Some("waiting"), None, Some("turn-1")),
            lifecycle_row(4, "running", None, None, Some("turn-1")),
            lifecycle_row(5, "running", None, None, Some("turn-1")),
            lifecycle_row(6, "interrupted", Some("user_abort"), None, Some("turn-1")),
            lifecycle_row(7, "failed", Some("late_failure"), None, Some("turn-1")),
            lifecycle_row(8, "completed", None, None, Some("turn-1")),
        ];
        let projected = page(&rows);
        assert_eq!(
            projected
                .entries
                .iter()
                .map(|entry| (entry.label.as_str(), entry.result))
                .collect::<Vec<_>>(),
            [
                ("Turn started", WorkLogResult::Started),
                ("Turn paused · waiting", WorkLogResult::Recorded),
                ("Turn resumed", WorkLogResult::Started),
                ("Turn interrupted · user_abort", WorkLogResult::Interrupted),
                ("Turn failed · late_failure", WorkLogResult::Failed),
                ("Turn completed", WorkLogResult::Completed),
            ]
        );
        assert!(
            projected
                .entries
                .iter()
                .all(|entry| entry.action == WorkLogAction::Lifecycle)
        );
    }

    #[test]
    fn v2_g05_codex_check_cooccurrence() {
        // Codex/Pi/OpenCode result shape: generic Tool succeeded + typed Check
        // passed for one exact native occurrence and timestamp.
        let tool = tool_row(
            1,
            "shell",
            "succeeded",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-check"),
        );
        let mut check = tool.clone();
        check.event_id = "event-check".into();
        check.kind = ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        };
        let projected = page(&[tool.clone(), check.clone()]);
        assert_eq!(
            projected.entries.len(),
            1,
            "one native check occurrence produces one entry: {:?}",
            projected
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        let entry = &projected.entries[0];
        assert_eq!(entry.action, WorkLogAction::Check);
        assert_eq!(entry.label, "test · passed");
        assert_eq!(entry.result, WorkLogResult::Passed);
        assert_eq!(entry.check_category.as_deref(), Some("test"));
        assert_eq!(entry.id.operation_id.as_deref(), Some("call-check"));
        assert_eq!(entry.id.worker_id.as_deref(), Some("worker-a"));

        // Failure class also collapses (mapped vocabulary, not raw equality).
        let failed_tool = tool_row(
            2,
            "shell",
            "failed",
            None,
            Some("turn-1"),
            Some("call-failed-check"),
        );
        let mut failed_check = failed_tool.clone();
        failed_check.event_id = "event-failed-check".into();
        failed_check.kind = ObservationKind::Check {
            category: "lint".into(),
            result: "failed".into(),
        };
        let failed = page(&[failed_tool, failed_check]);
        assert_eq!(failed.entries.len(), 1);
        assert_eq!(failed.entries[0].action, WorkLogAction::Check);
        assert_eq!(failed.entries[0].label, "lint · failed");
        assert_eq!(failed.entries[0].result, WorkLogResult::Failed);

        // Invocation shape: an earlier generic start plus co-occurring generic
        // result and typed Check still yields one Check entry, not Command.
        let start = tool_row(
            3,
            "shell",
            "started",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-check-run"),
        );
        let mut result = start.clone();
        result.event_id = "event-check-run-result".into();
        result.observed_at_unix_ns = 4_000_000_000;
        result.kind = ObservationKind::Tool {
            category: "shell".into(),
            result: "succeeded".into(),
        };
        let mut typed = result.clone();
        typed.event_id = "event-check-run".into();
        typed.kind = ObservationKind::Check {
            category: "lint".into(),
            result: "passed".into(),
        };
        let invoked = page(&[start, result, typed]);
        assert_eq!(invoked.entries.len(), 1);
        assert_eq!(invoked.entries[0].action, WorkLogAction::Check);
        assert_eq!(invoked.entries[0].label, "lint · passed");
        assert_eq!(invoked.entries[0].result, WorkLogResult::Passed);
        assert_eq!(
            invoked.entries[0].id.operation_id.as_deref(),
            Some("call-check-run")
        );
    }

    #[test]
    fn v2_g05_pull_request_cooccurrence() {
        let tool = tool_row(
            1,
            "shell",
            "succeeded",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-pr"),
        );
        let mut pull_request = tool.clone();
        pull_request.event_id = "event-pr".into();
        pull_request.kind = ObservationKind::PullRequestRaised {
            repository: "owner/repo".into(),
            number: 42,
        };
        let projected = page(&[tool.clone(), pull_request.clone()]);
        assert_eq!(
            projected.entries.len(),
            1,
            "generic shell + typed pull request is one action: {:?}",
            projected
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        let entry = &projected.entries[0];
        assert_eq!(entry.action, WorkLogAction::PullRequest);
        assert_eq!(entry.label, "Opened PR owner/repo#42");
        assert_eq!(entry.result, WorkLogResult::Succeeded);
        assert_eq!(entry.id.operation_id.as_deref(), Some("call-pr"));

        // Invocation shape with an earlier start also keeps typed detail and
        // the successful result once.
        let start = tool_row(
            2,
            "shell",
            "started",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-pr-run"),
        );
        let mut result = start.clone();
        result.event_id = "event-pr-run-result".into();
        result.observed_at_unix_ns = 3_000_000_000;
        result.kind = ObservationKind::Tool {
            category: "shell".into(),
            result: "succeeded".into(),
        };
        let mut typed = result.clone();
        typed.event_id = "event-pr-run".into();
        typed.kind = ObservationKind::PullRequestRaised {
            repository: "owner/repo".into(),
            number: 43,
        };
        let invoked = page(&[start, result, typed]);
        assert_eq!(invoked.entries.len(), 1);
        assert_eq!(invoked.entries[0].action, WorkLogAction::PullRequest);
        assert_eq!(invoked.entries[0].label, "Opened PR owner/repo#43");
        assert_eq!(invoked.entries[0].result, WorkLogResult::Succeeded);
        assert_eq!(
            invoked.entries[0].id.operation_id.as_deref(),
            Some("call-pr-run")
        );
    }

    #[test]
    fn v2_g05_claude_edit_cooccurrence() {
        // Claude Write/Edit shape: generic file Tool started + typed FileEdit
        // at the same identity and timestamp.
        let tool = tool_row(
            1,
            "file",
            "started",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-edit"),
        );
        let mut edit = tool.clone();
        edit.event_id = "event-edit".into();
        edit.kind = ObservationKind::FileEdit(agenturm_kernel::FileEdit {
            added: 2,
            updated: 1,
            deleted: 0,
            moved: 0,
        });
        let projected = page(&[tool.clone(), edit.clone()]);
        assert_eq!(
            projected.entries.len(),
            1,
            "generic file start + typed edit is one edit entry: {:?}",
            projected
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        let entry = &projected.entries[0];
        assert_eq!(entry.action, WorkLogAction::FileEdit);
        assert_eq!(
            entry.label,
            "Edit · target not captured · 2 added · 1 updated"
        );
        assert_eq!(
            entry.edit_counts,
            Some(WorkEditCounts {
                added: 2,
                updated: 1,
                deleted: 0,
                moved: 0,
            })
        );
        assert_eq!(entry.result, WorkLogResult::Started);
        assert_eq!(entry.id.operation_id.as_deref(), Some("call-edit"));

        // Full Claude shape: a later generic tool result with the same exact
        // operation identity enriches the same edit entry instead of adding
        // another tool row.
        let mut result = tool.clone();
        result.event_id = "event-edit-result".into();
        result.observed_at_unix_ns = 2_000_000_000;
        result.kind = ObservationKind::Tool {
            category: "other".into(),
            result: "succeeded".into(),
        };
        let completed = page(&[tool, edit, result]);
        assert_eq!(completed.entries.len(), 1);
        assert_eq!(completed.entries[0].action, WorkLogAction::FileEdit);
        assert_eq!(
            completed.entries[0].label,
            "Edit · target not captured · 2 added · 1 updated"
        );
        assert_eq!(completed.entries[0].result, WorkLogResult::Succeeded);
        assert_eq!(
            completed.entries[0]
                .id
                .result
                .as_ref()
                .map(|position| position.event_id.as_str()),
            Some("event-edit-result")
        );
    }

    #[test]
    fn v2_g05_pi_and_codex_file_change_cooccurrence() {
        // Pi write/edit shape: generic file Tool started + typed FileChange
        // at the same identity and timestamp.
        let tool = tool_row(
            1,
            "file",
            "started",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-pi-edit"),
        );
        let mut change = tool.clone();
        change.event_id = "event-file-change".into();
        change.kind = ObservationKind::FileChange(agenturm_kernel::FileChange {
            files: 2,
            digest: "a".repeat(64),
        });
        let projected = page(&[tool.clone(), change.clone()]);
        assert_eq!(
            projected.entries.len(),
            1,
            "generic file start + typed FileChange is one edit entry: {:?}",
            projected
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        let entry = &projected.entries[0];
        assert_eq!(entry.action, WorkLogAction::FileEdit);
        assert_eq!(
            entry.label,
            "Edit · 2 reported targets · target not captured"
        );
        assert_eq!(entry.edit_counts, None);
        assert_eq!(entry.target, None);
        assert_eq!(entry.result, WorkLogResult::Started);
        assert_eq!(entry.id.operation_id.as_deref(), Some("call-pi-edit"));

        // Pi completion shape keeps the later successful result on that same
        // edit entry.
        let mut result = tool.clone();
        result.event_id = "event-pi-edit-result".into();
        result.observed_at_unix_ns = 2_000_000_000;
        result.kind = ObservationKind::Tool {
            category: "file".into(),
            result: "succeeded".into(),
        };
        let completed = page(&[tool, change, result]);
        assert_eq!(completed.entries.len(), 1);
        assert_eq!(completed.entries[0].action, WorkLogAction::FileEdit);
        assert_eq!(
            completed.entries[0].label,
            "Edit · 2 reported targets · target not captured"
        );
        assert_eq!(completed.entries[0].result, WorkLogResult::Succeeded);

        // Codex FileChange shape: generic file Tool succeeded + typed FileEdit
        // at the same identity and timestamp keeps counts and result once.
        let codex_tool = tool_row(
            3,
            "file",
            "succeeded",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-codex-edit"),
        );
        let mut codex_edit = codex_tool.clone();
        codex_edit.event_id = "event-codex-edit".into();
        codex_edit.kind = ObservationKind::FileEdit(agenturm_kernel::FileEdit {
            added: 1,
            updated: 2,
            deleted: 0,
            moved: 0,
        });
        let codex_page = page(&[codex_tool, codex_edit]);
        assert_eq!(codex_page.entries.len(), 1);
        assert_eq!(codex_page.entries[0].action, WorkLogAction::FileEdit);
        assert_eq!(
            codex_page.entries[0].label,
            "Edit · target not captured · 1 added · 2 updated"
        );
        assert_eq!(codex_page.entries[0].result, WorkLogResult::Succeeded);
        assert_eq!(
            codex_page.entries[0]
                .edit_counts
                .map(|counts| (counts.added, counts.updated)),
            Some((1, 2))
        );
    }

    #[test]
    fn v2_g05_completed_result() {
        let invoked = page(&[
            tool_row(
                1,
                "shell",
                "started",
                None,
                Some("turn-1"),
                Some("call-completed"),
            ),
            tool_row(
                2,
                "shell",
                "completed",
                None,
                Some("turn-1"),
                Some("call-completed"),
            ),
        ]);
        assert_eq!(invoked.entries.len(), 1);
        assert_eq!(invoked.entries[0].result, WorkLogResult::Completed);

        let result_only = page(&[tool_row(
            3,
            "shell",
            "completed",
            None,
            Some("turn-1"),
            Some("call-only-completed"),
        )]);
        assert_eq!(result_only.entries.len(), 1);
        assert_eq!(result_only.entries[0].result, WorkLogResult::Completed);
    }
}
