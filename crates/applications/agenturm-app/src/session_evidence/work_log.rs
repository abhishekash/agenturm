//! Typed developer work-log projection from admitted observations.
//!
//! One bounded retained page in, one chronological list of developer
//! actions out. Metrics, usage, cost, host samples and trace dumps never
//! produce rows. Start/finish records for one operation occurrence are
//! correlated into a single entry; reused operation ids in another turn,
//! worker or source stay separate; a turnless result never inherits the
//! visible turn. Missing command, directory, exit code, target or
//! arguments stay explicitly "not captured" — the projection invents
//! nothing the retained evidence did not record. Routine collection and
//! unsupported-record diagnostics stay in Findings/Diagnostics instead of
//! becoming default actions or latest-selection candidates; material
//! coverage loss is stated once and genuine reported errors stay visible
//! without exposing machine diagnostic codes in default rows.

use std::collections::{BTreeMap, BTreeSet};

use agenturm_kernel::operation_lifecycle::{OperationKey, reduce_operations};
use agenturm_kernel::work_summary::{ChangeEvidence, FactRef};
use agenturm_kernel::{MetricRow, Observation, ObservationKind, ObservationPosition, ReadSnapshot};
use agenturm_ui::work_log::provider_label;
use agenturm_ui::{
    EvidenceRow, EvidenceSpec, EvidenceTable, WorkActor, WorkAgent, WorkEditCounts, WorkLogAction,
    WorkLogCoverage, WorkLogEntry, WorkLogEntryId, WorkLogPage, WorkLogResult,
};

use super::{metric, observation_order};
use crate::inspector_activity::operation_detail;

/// Empty states for a Work log page with no developer actions. Diagnostics
/// stay in Findings, so a diagnostics-only page still gives a concrete
/// destination instead of a blank grid; a partial page also offers the older
/// page action.
const EMPTY_ACTIONS: &str = "No recorded actions on this page · diagnostics in Findings (7).";
const EMPTY_ACTIONS_PARTIAL: &str =
    "No recorded actions on this page · coverage is partial · diagnostics in Findings (7).";
const EMPTY_ACTIONS_OLDER: &str = "No recorded actions on this page · coverage is partial · ] older page · diagnostics in Findings (7).";

/// Mixed-scope rows carry an actor column; a single actor scope does not
/// repeat a role marker on every row.
pub(super) const WORK_LOG: EvidenceSpec = EvidenceSpec {
    title: "Work log",
    inspector: "Selected operation",
    columns: &[("Time", 2), ("Actor", 2), ("Action", 5), ("Result", 2)],
    empty: EMPTY_ACTIONS,
};

pub(super) const WORK_LOG_SINGLE: EvidenceSpec = EvidenceSpec {
    title: "Work log",
    inspector: "Selected operation",
    columns: &[("Time", 2), ("Action", 6), ("Result", 2)],
    empty: EMPTY_ACTIONS,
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

/// How one retained diagnostic participates in the default Work log. This is
/// driven by the typed diagnostic observation fields only: no provider-name
/// branches and no parsing of formatted labels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiagnosticPolicy {
    /// Routine unsupported-record or collection notice. It stays available
    /// in Findings/Diagnostics but is never a default action or latest row.
    CollectionNotice,
    /// The retained history may be incomplete (a source gap, oversized or
    /// unrecoverable record, unavailable or unresolved outcome). It stays out
    /// of default rows and the page explains the material loss once.
    MaterialLoss,
    /// An error-severity diagnostic is a recorded failure. It remains visible
    /// without exposing its diagnostic code in default rows.
    ReportedFailure,
}

fn diagnostic_policy(kind: &ObservationKind) -> Option<DiagnosticPolicy> {
    let ObservationKind::Diagnostic { code, severity } = kind else {
        return None;
    };
    let code = code.trim();
    let severity = severity.trim().to_ascii_lowercase();
    if matches!(severity.as_str(), "error" | "critical" | "fatal") {
        return Some(if code.starts_with("unsupported_") {
            DiagnosticPolicy::CollectionNotice
        } else {
            DiagnosticPolicy::ReportedFailure
        });
    }
    let routine = code.starts_with("unsupported_")
        || matches!(severity.as_str(), "info" | "notice" | "debug");
    Some(if routine {
        DiagnosticPolicy::CollectionNotice
    } else {
        DiagnosticPolicy::MaterialLoss
    })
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
    let material_loss = rows
        .iter()
        .any(|row| diagnostic_policy(&row.kind) == Some(DiagnosticPolicy::MaterialLoss));

    let evidence_refs: Vec<&Observation> = rows.to_vec();
    let mut consumed: BTreeSet<(String, String, u32)> = BTreeSet::new();
    let mut entries: Vec<WorkLogEntry> = Vec::new();

    // E03 shared operation reducer: confirmed start/result cycles display once,
    // unbound results stay standalone, and reported changes are never promoted
    // to verified mutations. Typed enriched facts (Check, PullRequestRaised,
    // FileEdit/FileChange) co-occurring with a generic Tool row for one exact
    // native occurrence enrich that action instead of adding a duplicate row.
    // Turn lifecycle, session bookkeeping and discovery activity are not
    // developer actions: they never produce work-log rows.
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
        for group in split_ambiguous_invocation(&invocation_rows) {
            candidates.push(ActionCandidate {
                rows: group,
                operation_key: Some(invocation.key.clone()),
                from_invocation: true,
                merged: false,
            });
        }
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
        if diagnostic_policy(&row.kind)
            .is_some_and(|policy| policy != DiagnosticPolicy::ReportedFailure)
        {
            continue;
        }
        match &row.kind {
            ObservationKind::Tool { .. }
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
            partial: truncated || material_loss,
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

/// Metrics, usage, cost, host samples, trace-internal records, session/turn
/// bookkeeping and discovery activity are not developer work and never appear
/// in the log (they keep their own views or are bookkeeping only).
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
            | ObservationKind::Lifecycle { .. }
            | ObservationKind::SessionStarted
            | ObservationKind::SessionEnded
            | ObservationKind::Activity { .. }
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
        let ObservationKind::Tool {
            category, result, ..
        } = &row.kind
        else {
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

/// One invocation produced by the shared reducer contains exactly one proven
/// start cycle. When two concurrent starts share one operation identity the
/// reducer cannot tell which completion belongs to which start, so any facts
/// carrying two distinct completion occurrences are split instead of pairing
/// or dropping one. Sequential start/result cycles arrive here already split
/// by the reducer; duplicate rows for one occurrence stay together and are
/// removed later by `dedup_occurrence`.
fn split_ambiguous_invocation<'a>(rows: &[&'a Observation]) -> Vec<Vec<&'a Observation>> {
    let mut occurrences: Vec<(u64, WorkLogResult)> = Vec::new();
    for &row in rows {
        let Some(raw) = result_of(row) else {
            continue;
        };
        if raw == "started" {
            continue;
        }
        let occurrence = (row.observed_at_unix_ns, map_result(&raw, false));
        if !occurrences.contains(&occurrence) {
            occurrences.push(occurrence);
        }
    }
    if occurrences.len() <= 1 {
        return vec![rows.to_vec()];
    }
    let mut groups: Vec<Vec<&'a Observation>> = Vec::new();
    for &row in rows {
        let Some(raw) = result_of(row) else {
            continue;
        };
        if raw == "started" {
            groups.push(vec![row]);
            continue;
        }
        let occurrence = (row.observed_at_unix_ns, map_result(&raw, false));
        if let Some(group) = groups.iter_mut().find(|group| {
            group.iter().all(|existing| {
                result_of(existing)
                    .filter(|raw| *raw != "started")
                    .is_some_and(|existing_raw| {
                        existing.observed_at_unix_ns == row.observed_at_unix_ns
                            && map_result(&existing_raw, false) == occurrence.1
                    })
            }) && group
                .iter()
                .any(|existing| result_of(existing).is_some_and(|raw| raw != "started"))
        }) {
            group.push(row);
        } else {
            groups.push(vec![row]);
        }
    }
    groups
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
    let result_reason: Option<String> = None;
    let mut live_mcp_duration = None;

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
            duration_ns,
            ..
        } = &row.kind
        {
            mcp_server.clone_from(server);
            mcp_tool.clone_from(tool);
            live_mcp_duration = *duration_ns;
            label = match (server, tool) {
                (Some(server), Some(tool)) => format!("{server} / {tool}"),
                (Some(server), None) => format!("{server} / call"),
                (None, Some(tool)) => tool.clone(),
                (None, None) => format!("MCP {}", method.as_str()),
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
                    "Edit · {}",
                    edit_counts.expect("counts set above").summary()
                );
            }
            ObservationKind::FileChange(change) => {
                label = format!(
                    "Edit · {} reported target{}",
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
                    label = "Shell command".into();
                }
                "file" => {
                    action = WorkLogAction::FileOperation;
                    label = "File operation".into();
                }
                "mcp" => {
                    action = WorkLogAction::Mcp;
                    label = "MCP call".into();
                }
                other => {
                    action = WorkLogAction::Diagnostic;
                    label = format!("Tool · {other}");
                }
            }
        }
    } else {
        // Standalone approved request, delegation, PR or diagnostic facts.
        match &first.kind {
            ObservationKind::Message { role } if role == "user" => {
                action = WorkLogAction::UserRequest;
                label = "User request".into();
                result = WorkLogResult::Recorded;
            }
            ObservationKind::Message { .. } => return None,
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
                // Only an open approval request is an action; the later
                // closed state is lifecycle bookkeeping for the same request.
                if request.state != NativeRequestState::Requested {
                    return None;
                }
                action = WorkLogAction::Permission;
                result = WorkLogResult::Started;
                label = format!("Approval requested · {}", request.request_kind.as_str());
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
            ObservationKind::Diagnostic { severity, .. } => {
                action = WorkLogAction::Diagnostic;
                let severity = severity.trim().to_ascii_lowercase();
                result = match severity.as_str() {
                    "error" | "critical" | "fatal" => WorkLogResult::Failed,
                    "warning" => WorkLogResult::Recorded,
                    _ => WorkLogResult::Unknown,
                };
                // Default rows never expose machine diagnostic codes; the
                // exact code stays in Findings/Diagnostics with the full record.
                label = match severity.as_str() {
                    "error" | "critical" | "fatal" => "Reported error".into(),
                    "warning" => "Reported warning".into(),
                    _ => "Reported notice".into(),
                };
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
    let started_row = rows.iter().copied().find(|row| is_started(row));
    let duration_ns = live_mcp_duration.or_else(|| {
        let start = started_row?;
        let finish = terminal?;
        (start.observed_at_unix_ns != 0 && finish.observed_at_unix_ns >= start.observed_at_unix_ns)
            .then_some(finish.observed_at_unix_ns - start.observed_at_unix_ns)
    });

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
        duration_ns,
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
    // Actor appears only when the loaded rows belong to more than one
    // source/worker scope; a single-scope log never repeats a role marker.
    let mut actors: Vec<(&str, Option<&str>)> = Vec::new();
    for entry in &page.entries {
        let key = (entry.id.source_id.as_str(), entry.id.worker_id.as_deref());
        if !actors.contains(&key) {
            actors.push(key);
        }
    }
    let mixed = actors.len() > 1;
    let mut spec = if mixed { WORK_LOG } else { WORK_LOG_SINGLE };
    if page.entries.is_empty() {
        spec.empty = if page.older.is_some() {
            EMPTY_ACTIONS_OLDER
        } else if page.coverage.partial {
            EMPTY_ACTIONS_PARTIAL
        } else {
            EMPTY_ACTIONS
        };
    }
    let mut table = spec.table(
        page.entries
            .iter()
            .map(|entry| {
                let action = action_label(entry);
                let mut cells = vec![agenturm_ui::work_log::clock_label(
                    entry.observed_at_unix_ns,
                )];
                if mixed {
                    cells.push(if exact_agent {
                        entry.actor.label().to_owned()
                    } else {
                        format!(
                            "{} · {}",
                            provider_label(&entry.id.source_id),
                            entry.actor.label()
                        )
                    });
                }
                cells.push(action);
                cells.push(entry.result.label().to_owned());
                EvidenceRow {
                    cells,
                    details: entry_details(entry),
                }
            })
            .collect(),
    );
    // An empty Work log keeps one pane: never show an empty detail side pane
    // under an empty list.
    table.plain_empty = page.entries.is_empty();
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
    entry.action_label()
}

fn entry_details(entry: &WorkLogEntry) -> Vec<MetricRow> {
    // Row cells already carry time, actor (when mixed), action and result.
    // Details only add conditional facts and material uncertainty; repeated
    // cells, discovery placeholders and per-row missing-target notices are
    // omitted.
    let mut details = Vec::new();
    if let Some(reason) = &entry.result_reason {
        details.push(metric("Reason", reason.clone()));
    }
    if let Some(duration) = entry.duration_label() {
        details.push(metric("Duration", duration));
    }
    if let Some(exit) = entry.exit_code_label() {
        details.push(metric("Exit code", exit.replace("exit ", "")));
    }
    match entry.action {
        WorkLogAction::UserRequest => details.push(metric("Prompt", "P opens prompt history")),
        WorkLogAction::FileOperation => {
            details.push(metric("Target", "Not recorded"));
        }
        WorkLogAction::FileEdit => {
            if let Some(counts) = entry.edit_counts {
                details.push(metric("Reported change", counts.summary()));
            } else {
                details.push(metric("Paths", "Not captured · reported file count only"));
            }
            details.push(metric(
                "Verification",
                "Harness-reported counts · disk contents not checked",
            ));
        }
        WorkLogAction::Command => {
            details.push(metric("Command", entry.permitted_command_label()));
            let output = entry.output_field();
            details.push(metric(output.label, output.value));
        }
        WorkLogAction::Check => {
            if let Some(category) = &entry.check_category {
                details.push(metric("Check", category.clone()));
            }
            details.push(metric("Recorded result", entry.result.label()));
        }
        WorkLogAction::Mcp => {
            let mut described = false;
            if let Some(server) = &entry.mcp_server {
                details.push(metric("Server", server.clone()));
                described = true;
            }
            if let Some(tool) = &entry.mcp_tool {
                details.push(metric("Operation", tool.clone()));
                described = true;
            }
            if !described && entry.detail.is_none() {
                details.push(metric("Operation", "Not recorded"));
            }
        }
        WorkLogAction::Permission => details.push(metric(
            "Note",
            "A recorded decision does not prove a grant is still active",
        )),
        WorkLogAction::Delegation => {
            details.push(metric("Worker", "Exact ids are technical references (#)"));
        }
        WorkLogAction::PullRequest => {
            details.push(metric("State", "Recorded from typed evidence"));
        }
        WorkLogAction::Lifecycle => {}
        WorkLogAction::Diagnostic => details.push(metric(
            "Detail",
            "Exact code and record are in Findings (7)",
        )),
    }
    if let Some(detail) = &entry.detail
        && entry.action != WorkLogAction::Command
    {
        details.push(metric(
            "Private detail",
            match detail.kind {
                agenturm_ui::OperationDetailKind::Command => "Enter reads permitted output",
                agenturm_ui::OperationDetailKind::Edit => "e edit · grant required",
                agenturm_ui::OperationDetailKind::Mcp => "M enters · grant required",
            },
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
                operation: None,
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
                    operation: None,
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
                    operation: None,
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
        assert_eq!(page.entries[0].label, "Shell command");
        assert_eq!(page.entries[0].duration_ns, Some(2_000_000_000));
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
                operation: None,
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
                    operation: None,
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
                    operation: None,
                },
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
        ]);
        assert_eq!(failed.entries.len(), 1);
        assert_eq!(failed.entries[0].result, WorkLogResult::Failed);
        assert_eq!(failed.entries[0].exit_code, None);
        assert_eq!(failed.entries[0].duration_ns, Some(1_000_000_000));
        let details = super::entry_details(&failed.entries[0]);
        assert!(
            details
                .iter()
                .any(|d| d.label == "Output" && d.value.contains("Not retained"))
        );
        assert!(details.iter().all(|d| d.label != "Missing"));
        assert!(details.iter().all(|d| !d.value.contains("Unreported")));
    }

    #[test]
    fn reused_operation_ids_stay_separate_across_turns_and_workers() {
        let rows = vec![
            row(
                1,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                    operation: None,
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
                    operation: None,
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
                    operation: None,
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
                    operation: None,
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
                    operation: None,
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
                    operation: None,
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
                    operation: None,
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
                    operation: None,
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
                    operation: None,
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
                operation: None,
            },
            None,
            Some("turn-1"),
            Some("call-1"),
        )];
        let page = page(&rows);
        assert_eq!(page.entries[0].action, WorkLogAction::FileOperation);
        assert_eq!(page.entries[0].label, "File operation");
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
        assert!(
            page.entries
                .iter()
                .all(|entry| entry.action != WorkLogAction::Lifecycle),
            "turn lifecycle is bookkeeping and yields no row"
        );
    }

    #[test]
    fn codex_shell_segment_links_the_invocation_command_detail() {
        let mut invocation = row(
            1,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "succeeded".into(),
                operation: None,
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
        // The private detail is offered through the permitted reader, never
        // as a per-row filler notice or raw command text.
        let details = super::entry_details(&page.entries[0]);
        assert!(
            details
                .iter()
                .any(|d| d.label == "Output" && d.value.contains("Enter reads permitted output"))
        );
        assert!(details.iter().all(|d| d.label != "Missing"));
        assert!(
            page.entries[0]
                .copy_text(false)
                .contains("Enter reads permitted output")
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
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].action, WorkLogAction::UserRequest);
        assert_eq!(page.entries[0].label, "User request");
        assert!(page.entries[0].turn_boundary());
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
        assert!(
            projected
                .entries
                .iter()
                .all(|entry| entry.action != WorkLogAction::Lifecycle),
            "turn lifecycle is bookkeeping, not a work-log action: {:?}",
            projected
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            projected
                .entries
                .iter()
                .map(|entry| (entry.label.as_str(), entry.result))
                .collect::<Vec<_>>(),
            [("Shell command", WorkLogResult::Succeeded)]
        );

        // The workspace timeline drops the same bookkeeping rows.
        let refs: Vec<&Observation> = rows.iter().collect();
        let workspace = project_workspace(&refs, ReadSnapshot::default(), false);
        assert_eq!(workspace.entries.len(), 1);
        assert_eq!(workspace.entries[0].label, "Shell command");

        // Bookkeeping alone yields the concise empty state.
        let turnless = vec![
            lifecycle_row(10, "running", None, None, None),
            lifecycle_row(11, "running", None, None, None),
            row(12, ObservationKind::SessionStarted, None, None, None),
            row(
                13,
                ObservationKind::Activity {
                    category: "session_discovered".into(),
                },
                None,
                None,
                None,
            ),
        ];
        let turnless_page = page(&turnless);
        assert!(turnless_page.entries.is_empty());
        let table = evidence_table(&turnless_page, true);
        assert!(table.rows.is_empty());
        assert_eq!(table.spec.empty, EMPTY_ACTIONS);
        assert!(table.plain_empty);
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
        assert_eq!(entry.label, "Shell command");
        assert_eq!(entry.duration_ns, Some(1_000_000_000));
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
        // One worker scope: no repeated Actor role column.
        assert_eq!(table.spec.columns.len(), 3);
        assert_eq!(table.rows[0].cells[1], "Shell command");
        assert_eq!(table.rows[0].cells[2], "Succeeded");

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
        assert_eq!(projected.entries.len(), 3);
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
                && entry.label == "File operation"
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
            partial
                .entries
                .iter()
                .all(|entry| entry.action != WorkLogAction::Lifecycle),
            "truncated page keeps no lifecycle filler: {:?}",
            partial
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        let results: Vec<_> = partial
            .entries
            .iter()
            .filter(|entry| entry.id.operation_id.as_deref() == Some("call-result-only"))
            .collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].result, WorkLogResult::Failed);
        assert_eq!(results[0].id.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(partial.entries.len(), 1);
        assert!(partial.coverage.partial);
        let older = partial
            .older
            .as_ref()
            .expect("truncated page keeps the continuation cursor");
        assert_eq!(older.event_id, "event-1");
        assert_eq!(older.revision, 0);
        assert!(partial.newer.is_none());

        // Positive control: the complete page still keeps the result-only
        // operation evidence and never adds bookkeeping rows.
        let complete = project_session(
            &refs,
            WorkAgent::new("harness.codex", "session-a"),
            ReadSnapshot::default(),
            false,
        );
        assert!(
            complete
                .entries
                .iter()
                .all(|entry| entry.action != WorkLogAction::Lifecycle)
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

        // Turnless running rows are bookkeeping only, on partial pages too.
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
        assert!(turnless_partial.entries.is_empty());
        let turnless_table = evidence_table(&turnless_partial, true);
        assert!(turnless_table.rows.is_empty());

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
            ["Shell command"]
        );
        let table = evidence_table(&projected, true);
        assert_eq!(table.rows.len(), 1);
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
        assert_eq!(command.duration_ns, Some(1_000_000_000));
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
        assert!(
            projected.entries.is_empty(),
            "turn lifecycle transitions are bookkeeping, not actions: {:?}",
            projected
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        assert!(
            projected
                .entries
                .iter()
                .all(|entry| { entry.action != WorkLogAction::Lifecycle })
        );
        let table = evidence_table(&projected, true);
        assert!(table.rows.is_empty());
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
            operation: None,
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
            operation: None,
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
        assert_eq!(entry.label, "Edit · 2 added · 1 updated");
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
            operation: None,
        };
        let completed = page(&[tool, edit, result]);
        assert_eq!(completed.entries.len(), 1);
        assert_eq!(completed.entries[0].action, WorkLogAction::FileEdit);
        assert_eq!(completed.entries[0].label, "Edit · 2 added · 1 updated");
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
        assert_eq!(entry.label, "Edit · 2 reported targets");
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
            operation: None,
        };
        let completed = page(&[tool, change, result]);
        assert_eq!(completed.entries.len(), 1);
        assert_eq!(completed.entries[0].action, WorkLogAction::FileEdit);
        assert_eq!(completed.entries[0].label, "Edit · 2 reported targets");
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
        assert_eq!(codex_page.entries[0].label, "Edit · 1 added · 2 updated");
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

    #[test]
    fn actions_project_requests_edits_checks_commands_delegation_and_approvals_in_order() {
        use agenturm_kernel::native_review::{
            NativeRequest, NativeRequestKind, NativeRequestState,
        };
        let mut approval = row(
            2,
            ObservationKind::NativeRequest(NativeRequest {
                request_id: "a".repeat(64),
                request_kind: NativeRequestKind::Approval,
                state: NativeRequestState::Requested,
            }),
            None,
            Some("turn-1"),
            None,
        );
        approval.event_id = "event-approval".into();
        let mut closed = approval.clone();
        closed.event_id = "event-approval-closed".into();
        closed.observed_at_unix_ns = 8_000_000_000;
        closed.kind = ObservationKind::NativeRequest(NativeRequest {
            request_id: "a".repeat(64),
            request_kind: NativeRequestKind::Approval,
            state: NativeRequestState::Closed,
        });
        let mut delegation = row(
            3,
            ObservationKind::WorkerSpawn(agenturm_kernel::WorkerSpawn {
                child_worker_id: "worker-b".into(),
            }),
            None,
            Some("turn-1"),
            None,
        );
        delegation.event_id = "event-delegation".into();
        let mut edit = tool_row(
            4,
            "file",
            "succeeded",
            None,
            Some("turn-1"),
            Some("call-edit"),
        );
        edit.kind = ObservationKind::FileEdit(agenturm_kernel::FileEdit {
            added: 3,
            updated: 0,
            deleted: 1,
            moved: 0,
        });
        edit.event_id = "event-edit".into();
        let mut check = tool_row(
            5,
            "shell",
            "failed",
            None,
            Some("turn-1"),
            Some("call-check"),
        );
        check.kind = ObservationKind::Check {
            category: "cargo test".into(),
            result: "failed".into(),
        };
        check.event_id = "event-check".into();
        let rows = vec![
            row(
                1,
                ObservationKind::Message {
                    role: "user".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            approval,
            closed,
            delegation,
            tool_row(
                4,
                "shell",
                "started",
                None,
                Some("turn-1"),
                Some("call-cmd"),
            ),
            tool_row(
                5,
                "shell",
                "succeeded",
                None,
                Some("turn-1"),
                Some("call-cmd"),
            ),
            edit,
            check,
            lifecycle_row(6, "running", None, None, Some("turn-1")),
            lifecycle_row(7, "completed", None, None, Some("turn-1")),
            row(8, ObservationKind::SessionStarted, None, None, None),
            row(
                9,
                ObservationKind::Activity {
                    category: "session_discovered".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
        ];
        let projected = page(&rows);
        let labels: Vec<_> = projected
            .entries
            .iter()
            .map(|entry| (entry.action, entry.label.as_str(), entry.result))
            .collect();
        assert_eq!(
            labels,
            [
                (
                    WorkLogAction::UserRequest,
                    "User request",
                    WorkLogResult::Recorded
                ),
                (
                    WorkLogAction::Permission,
                    "Approval requested · approval",
                    WorkLogResult::Started
                ),
                (
                    WorkLogAction::Delegation,
                    "Child worker declared",
                    WorkLogResult::Recorded
                ),
                (
                    WorkLogAction::Command,
                    "Shell command",
                    WorkLogResult::Succeeded
                ),
                (
                    WorkLogAction::FileEdit,
                    "Edit · 3 added · 1 deleted",
                    WorkLogResult::Recorded
                ),
                (
                    WorkLogAction::Check,
                    "cargo test · failed",
                    WorkLogResult::Failed
                ),
            ]
        );
        // No discovery, role or lifecycle filler appears.
        for entry in &projected.entries {
            assert_ne!(entry.action, WorkLogAction::Lifecycle);
            let lower = entry.label.to_ascii_lowercase();
            assert!(!lower.contains("discover"));
            assert!(!lower.contains("started") || entry.action == WorkLogAction::Permission);
            assert!(!entry.label.contains(" · Worker"));
        }
        // Only the open approval is an action; its closed bookkeeping row is not.
        assert_eq!(
            projected
                .entries
                .iter()
                .filter(|entry| entry.action == WorkLogAction::Permission)
                .count(),
            1
        );
    }

    #[test]
    fn actions_bookkeeping_only_page_is_empty_while_failed_operations_remain() {
        let bookkeeping = vec![
            row(1, ObservationKind::SessionStarted, None, None, None),
            lifecycle_row(2, "running", None, None, Some("turn-1")),
            lifecycle_row(3, "completed", None, None, Some("turn-1")),
            row(
                4,
                ObservationKind::Activity {
                    category: "session_metadata".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            row(
                5,
                ObservationKind::Message {
                    role: "assistant".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            row(6, ObservationKind::SessionEnded, None, None, None),
        ];
        let empty = page(&bookkeeping);
        assert!(empty.entries.is_empty());
        let table = evidence_table(&empty, true);
        assert!(table.rows.is_empty());
        assert_eq!(table.spec.empty, EMPTY_ACTIONS);
        assert!(table.plain_empty);
        assert_eq!(
            crate::session_evidence::work_log_rows(&empty, true)[0].value,
            "No recorded work for this session on this page"
        );

        let with_failure = vec![tool_row(
            7,
            "shell",
            "failed",
            None,
            Some("turn-1"),
            Some("call-failed"),
        )];
        let failed = page(&with_failure);
        assert_eq!(failed.entries.len(), 1);
        assert_eq!(failed.entries[0].result, WorkLogResult::Failed);
        assert_eq!(failed.entries[0].label, "Shell command");
    }

    #[test]
    fn collection_diagnostics_stay_in_findings_and_never_become_work_actions() {
        let rows = vec![
            row(
                1,
                ObservationKind::Message {
                    role: "user".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            tool_row(2, "shell", "started", None, Some("turn-1"), Some("call-1")),
            tool_row(
                3,
                "shell",
                "succeeded",
                None,
                Some("turn-1"),
                Some("call-1"),
            ),
            row(
                4,
                ObservationKind::Diagnostic {
                    code: "unsupported_opencode_message".into(),
                    severity: "warning".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            row(
                5,
                ObservationKind::Diagnostic {
                    code: "unsupported_pi_row".into(),
                    severity: "info".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            row(
                6,
                ObservationKind::Diagnostic {
                    code: "possible_source_gap".into(),
                    severity: "warning".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            tool_row(
                7,
                "shell",
                "started",
                None,
                Some("turn-1"),
                Some("call-live"),
            ),
            tool_row(
                8,
                "shell",
                "failed",
                None,
                Some("turn-1"),
                Some("call-failed"),
            ),
            row(
                9,
                ObservationKind::Diagnostic {
                    code: "unsupported_opencode_message".into(),
                    severity: "warning".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
        ];
        let projected = page(&rows);
        let labels: Vec<_> = projected
            .entries
            .iter()
            .map(|entry| (entry.action, entry.result, entry.label.as_str()))
            .collect();
        assert_eq!(
            labels,
            [
                (
                    WorkLogAction::UserRequest,
                    WorkLogResult::Recorded,
                    "User request"
                ),
                (
                    WorkLogAction::Command,
                    WorkLogResult::Succeeded,
                    "Shell command"
                ),
                (
                    WorkLogAction::Command,
                    WorkLogResult::Started,
                    "Shell command"
                ),
                (
                    WorkLogAction::Command,
                    WorkLogResult::Failed,
                    "Shell command"
                ),
            ]
        );
        // The trailing unsupported-message warning is not the latest action.
        let latest = projected.latest_entry().expect("latest action");
        assert_eq!(latest.action, WorkLogAction::Command);
        assert_eq!(latest.result, WorkLogResult::Failed);
        let summary = projected.state_summary().expect("state summary");
        assert_eq!(summary.action, "Shell command");
        assert_eq!(summary.result, WorkLogResult::Failed);

        // Material loss from a warning is explained once, not as a row or
        // repeated coverage text. Routine unsupported-message diagnostics
        // produce no coverage warning.
        assert!(projected.coverage.partial);
        let table = evidence_table(&projected, true);
        assert!(!table.plain_empty);
        assert_eq!(table.rows.len(), 4);
        let coverage: Vec<_> = table
            .context
            .iter()
            .filter(|row| row.label == "Coverage")
            .collect();
        assert_eq!(coverage.len(), 1);
        assert!(
            coverage[0]
                .value
                .contains("Earlier activity may be missing")
        );
        for entry in &projected.entries {
            assert_ne!(entry.action, WorkLogAction::Diagnostic);
        }
        let mut texts: Vec<&str> = Vec::new();
        for row in &table.rows {
            texts.extend(row.cells.iter().map(String::as_str));
            for detail in &row.details {
                texts.push(detail.label.as_str());
                texts.push(detail.value.as_str());
            }
        }
        for row in &table.context {
            texts.push(row.label.as_str());
            texts.push(row.value.as_str());
        }
        for text in texts {
            for forbidden in [
                "unsupported_opencode_message",
                "unsupported_pi_row",
                "possible_source_gap",
                " · warning",
            ] {
                assert!(
                    !text.contains(forbidden),
                    "default work log leaked {forbidden}: {text}"
                );
            }
        }

        // The diagnostics route keeps every diagnostic record and its code.
        let refs: Vec<&Observation> = rows.iter().collect();
        let findings = super::super::table::findings(&refs);
        assert_eq!(findings.rows.len(), 4);
        assert!(findings.rows.iter().any(|row| {
            row.cells
                .iter()
                .any(|cell| cell == "unsupported_opencode_message")
        }));
        assert!(
            findings
                .rows
                .iter()
                .any(|row| row.cells.iter().any(|cell| cell == "possible_source_gap"))
        );
    }

    #[test]
    fn diagnostics_only_page_offers_meaningful_empty_state_and_older_action() {
        let routine = vec![
            row(
                1,
                ObservationKind::Diagnostic {
                    code: "unsupported_opencode_message".into(),
                    severity: "warning".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            row(
                2,
                ObservationKind::Diagnostic {
                    code: "unsupported_claude_row".into(),
                    severity: "info".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
        ];
        let complete = page(&routine);
        assert!(complete.entries.is_empty());
        assert!(complete.latest_entry().is_none());
        assert!(complete.state_summary().is_none());
        assert!(!complete.coverage.partial);
        let complete_table = evidence_table(&complete, true);
        assert!(complete_table.rows.is_empty());
        assert!(complete_table.plain_empty);
        assert_eq!(complete_table.spec.empty, EMPTY_ACTIONS);
        assert!(complete_table.spec.empty.contains("diagnostics"));
        assert!(complete_table.spec.empty.contains("Findings"));
        assert!(
            complete_table
                .context
                .iter()
                .all(|row| row.label != "Coverage"),
            "routine diagnostics must not repeat coverage text: {:?}",
            complete_table.context
        );

        let workspace = project_workspace(
            &routine.iter().collect::<Vec<_>>(),
            ReadSnapshot::default(),
            false,
        );
        let workspace_table = evidence_table(&workspace, false);
        assert!(workspace_table.rows.is_empty());
        assert!(workspace_table.plain_empty);
        assert_eq!(workspace_table.spec.empty, EMPTY_ACTIONS);
        assert!(
            workspace_table
                .context
                .iter()
                .all(|row| row.label != "Coverage")
        );

        // A truncated page keeps its older cursor and names the older-page
        // action instead of leaving a dead-end empty log.
        let refs: Vec<&Observation> = routine.iter().collect();
        let partial = project_session(
            &refs,
            WorkAgent::new("harness.codex", "session-a"),
            ReadSnapshot::default(),
            true,
        );
        assert!(partial.entries.is_empty());
        let older = partial.older.as_ref().expect("older continuation");
        assert_eq!(older.event_id, "event-1");
        assert!(partial.coverage.partial);
        let partial_table = evidence_table(&partial, true);
        assert!(partial_table.rows.is_empty());
        assert!(partial_table.plain_empty);
        assert_eq!(partial_table.spec.empty, EMPTY_ACTIONS_OLDER);
        assert!(partial_table.spec.empty.contains("] older page"));
        assert!(partial_table.spec.empty.contains("Findings"));
        assert_eq!(
            partial_table
                .context
                .iter()
                .filter(|row| row.label == "Coverage")
                .count(),
            1
        );

        // A material coverage diagnostic with no actions explains partial
        // coverage once and still points at Findings.
        let material = vec![row(
            3,
            ObservationKind::Diagnostic {
                code: "possible_source_gap".into(),
                severity: "warning".into(),
            },
            None,
            Some("turn-1"),
            None,
        )];
        let gap = page(&material);
        assert!(gap.entries.is_empty());
        assert!(gap.coverage.partial);
        let gap_table = evidence_table(&gap, true);
        assert!(gap_table.plain_empty);
        assert_eq!(gap_table.spec.empty, EMPTY_ACTIONS_PARTIAL);
        assert_eq!(
            gap_table
                .context
                .iter()
                .filter(|row| row.label == "Coverage")
                .count(),
            1
        );
    }

    #[test]
    fn material_loss_once_and_reported_error_failure_stays_visible_code_free() {
        let rows = vec![
            tool_row(
                1,
                "shell",
                "failed",
                None,
                Some("turn-1"),
                Some("call-failed"),
            ),
            row(
                2,
                ObservationKind::Diagnostic {
                    code: "possible_source_gap".into(),
                    severity: "warning".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            row(
                3,
                ObservationKind::Diagnostic {
                    code: "possible_source_gap".into(),
                    severity: "warning".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
            row(
                4,
                ObservationKind::Diagnostic {
                    code: "provider_error_code".into(),
                    severity: "error".into(),
                },
                None,
                Some("turn-1"),
                None,
            ),
        ];
        let projected = page(&rows);
        let labels: Vec<_> = projected
            .entries
            .iter()
            .map(|entry| (entry.action, entry.result, entry.label.as_str()))
            .collect();
        assert_eq!(
            labels,
            [
                (
                    WorkLogAction::Command,
                    WorkLogResult::Failed,
                    "Shell command"
                ),
                (
                    WorkLogAction::Diagnostic,
                    WorkLogResult::Failed,
                    "Reported error"
                ),
            ]
        );
        // A genuine error diagnostic stays visible as a failure without its
        // machine code and without becoming a warning-only latest row.
        assert_eq!(
            projected.latest_entry().map(|entry| entry.label.as_str()),
            Some("Reported error")
        );
        assert_eq!(
            projected.state_summary().map(|summary| summary.result),
            Some(WorkLogResult::Failed)
        );
        let table = evidence_table(&projected, true);
        assert!(!table.plain_empty);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(
            table
                .context
                .iter()
                .filter(|row| row.label == "Coverage")
                .count(),
            1
        );
        assert_eq!(table.rows[0].cells[2], "Failed");
        assert_eq!(table.rows[1].cells[2], "Failed");
        let mut texts: Vec<&str> = Vec::new();
        for row in &table.rows {
            texts.extend(row.cells.iter().map(String::as_str));
            for detail in &row.details {
                texts.push(detail.label.as_str());
                texts.push(detail.value.as_str());
            }
        }
        for row in &table.context {
            texts.push(row.label.as_str());
            texts.push(row.value.as_str());
        }
        for text in texts {
            for forbidden in ["provider_error_code", "possible_source_gap"] {
                assert!(!text.contains(forbidden), "leaked {forbidden}: {text}");
            }
        }
        let detail = super::entry_details(&projected.entries[1]);
        assert!(
            detail
                .iter()
                .any(|row| row.label == "Detail" && row.value.contains("Findings"))
        );
        // Non-error warnings/materials are excluded, so fail filters keep
        // only real failures from the default actions.
        assert_eq!(
            agenturm_ui::WorkLogFilter::Failures.visible_indices(&projected.entries),
            vec![0, 1]
        );
    }

    #[test]
    fn diagnostic_policy_is_typed_and_provider_neutral() {
        use DiagnosticPolicy::{CollectionNotice, MaterialLoss, ReportedFailure};
        let policy = |code: &str, severity: &str| {
            diagnostic_policy(&ObservationKind::Diagnostic {
                code: code.into(),
                severity: severity.into(),
            })
        };
        assert_eq!(
            policy("unsupported_opencode_message", "warning"),
            Some(CollectionNotice)
        );
        assert_eq!(policy("unsupported_pi_row", "info"), Some(CollectionNotice));
        assert_eq!(
            policy("unsupported_future_record", "error"),
            Some(CollectionNotice)
        );
        assert_eq!(
            policy("some_collection_note", "info"),
            Some(CollectionNotice)
        );
        assert_eq!(
            policy("oversized_opencode_row", "warning"),
            Some(MaterialLoss)
        );
        assert_eq!(policy("possible_source_gap", "warning"), Some(MaterialLoss));
        assert_eq!(
            policy("some_outcome_unknown", "warning"),
            Some(MaterialLoss)
        );
        assert_eq!(policy("kiro_display_error", "error"), Some(ReportedFailure));
        assert_eq!(
            policy("generic_provider_error", "error"),
            Some(ReportedFailure)
        );
        assert_eq!(
            diagnostic_policy(&ObservationKind::Tool {
                category: "shell".into(),
                result: "failed".into(),
                operation: None,
            }),
            None
        );
    }

    #[test]
    fn links_join_start_result_and_check_by_exact_identity_and_preserve_references() {
        let start = tool_row(
            1,
            "shell",
            "started",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-1"),
        );
        let mut result = tool_row(
            2,
            "shell",
            "succeeded",
            Some("worker-a"),
            Some("turn-1"),
            Some("call-1"),
        );
        result.event_id = "codex:gen:1:tool-result".into();
        let mut start_codex = start.clone();
        start_codex.event_id = "codex:gen:1:tool".into();
        let mut check = result.clone();
        check.event_id = "codex:gen:1:check".into();
        check.observed_at_unix_ns = result.observed_at_unix_ns;
        check.kind = ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        };
        let projected = page(&[start_codex.clone(), result.clone(), check.clone()]);
        assert_eq!(
            projected.entries.len(),
            1,
            "one exact start, result and linked check form one action: {:?}",
            projected
                .entries
                .iter()
                .map(|entry| (&entry.label, entry.result))
                .collect::<Vec<_>>()
        );
        let entry = &projected.entries[0];
        assert_eq!(entry.action, WorkLogAction::Check);
        assert_eq!(entry.result, WorkLogResult::Passed);
        assert_eq!(entry.id.invocation.event_id, "codex:gen:1:tool");
        assert_eq!(
            entry.id.result.as_ref().map(|r| r.event_id.as_str()),
            Some("codex:gen:1:check")
        );
        assert_eq!(
            entry.detail.as_ref().map(|d| d.event_id.as_str()),
            Some("codex:gen:1:tool")
        );
        assert_eq!(entry.id.worker_id.as_deref(), Some("worker-a"));
        assert_eq!(entry.id.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(entry.id.operation_id.as_deref(), Some("call-1"));
        assert!(
            entry
                .reference_lines()
                .iter()
                .any(|line| line == "Result event  codex:gen:1:check · revision 0")
        );

        // A result in another worker/turn with the same operation id never joins.
        let other_turn = tool_row(
            3,
            "shell",
            "failed",
            Some("worker-a"),
            Some("turn-2"),
            Some("call-1"),
        );
        let split = page(&[start_codex, result, other_turn]);
        assert_eq!(split.entries.len(), 2);
        assert_eq!(split.entries[0].action, WorkLogAction::Command);
        assert_eq!(split.entries[0].result, WorkLogResult::Succeeded);
        assert!(split.entries[0].id.result.is_some());
        assert_eq!(split.entries[1].result, WorkLogResult::Failed);
        assert_eq!(split.entries[1].id.turn_id.as_deref(), Some("turn-2"));
        assert!(split.entries[1].id.result.is_none());
    }

    #[test]
    fn links_keep_concurrent_identical_commands_separate_without_duplicate_completions() {
        // Two simultaneous identical commands with distinct proven operation
        // identities remain two rows with their own results.
        let first_start = row(
            5,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "started".into(),
                operation: None,
            },
            None,
            Some("turn-1"),
            Some("call-a"),
        );
        let mut second_start = first_start.clone();
        second_start.identity.operation_id = Some("call-b".into());
        second_start.event_id = "event-2-start".into();
        let mut first_result = first_start.clone();
        first_result.event_id = "event-1-result".into();
        first_result.observed_at_unix_ns = 6_000_000_000;
        first_result.kind = ObservationKind::Tool {
            category: "shell".into(),
            result: "failed".into(),
            operation: None,
        };
        let mut second_result = second_start.clone();
        second_result.event_id = "event-2-result".into();
        second_result.observed_at_unix_ns = 6_000_000_000;
        second_result.kind = ObservationKind::Tool {
            category: "shell".into(),
            result: "succeeded".into(),
            operation: None,
        };
        let projected = page(&[first_start, second_start, first_result, second_result]);
        assert_eq!(projected.entries.len(), 2);
        let results: Vec<_> = projected
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.id.operation_id.as_deref(),
                    entry.result,
                    entry.observed_at_unix_ns,
                )
            })
            .collect();
        assert_eq!(
            results,
            [
                (Some("call-a"), WorkLogResult::Failed, 5_000_000_000),
                (Some("call-b"), WorkLogResult::Succeeded, 5_000_000_000),
            ]
        );
        for entry in &projected.entries {
            assert!(entry.id.result.is_some());
            assert_eq!(entry.duration_ns, Some(1_000_000_000));
        }

        // Two identical completion rows for one exact occurrence do not add a
        // second completion entry (generic + typed MCP duplicate).
        let start = tool_row(1, "mcp", "started", None, Some("turn-1"), Some("call-mcp"));
        let mut generic = start.clone();
        generic.event_id = "event-result".into();
        generic.observed_at_unix_ns = 2_000_000_000;
        generic.kind = ObservationKind::Tool {
            category: "mcp".into(),
            result: "failed".into(),
            operation: None,
        };
        let mut typed = generic.clone();
        typed.event_id = "event-result-typed".into();
        typed.kind = ObservationKind::McpCall {
            server: Some("github".into()),
            tool: Some("search_code".into()),
            method: agenturm_kernel::McpMethod::ToolsCall,
            duration_ns: Some(500_000_000),
            result: "failed".into(),
        };
        let one = page(&[start, generic, typed]);
        assert_eq!(one.entries.len(), 1);
        assert_eq!(one.entries[0].action, WorkLogAction::Mcp);
        assert_eq!(one.entries[0].result, WorkLogResult::Failed);
        assert_eq!(one.entries[0].label, "github / search_code");
        assert_eq!(one.entries[0].duration_ns, Some(500_000_000));
    }

    #[test]
    fn links_leave_ambiguous_concurrent_same_operation_id_unpaired() {
        let start_a = tool_row(
            1,
            "shell",
            "started",
            None,
            Some("turn-1"),
            Some("call-same"),
        );
        let mut start_b = start_a.clone();
        start_b.event_id = "event-2".into();
        start_b.observed_at_unix_ns = 2_000_000_000;
        let mut result_a = tool_row(
            2,
            "shell",
            "failed",
            None,
            Some("turn-1"),
            Some("call-same"),
        );
        result_a.event_id = "event-3".into();
        result_a.observed_at_unix_ns = 3_000_000_000;
        let mut result_b = tool_row(
            2,
            "shell",
            "succeeded",
            None,
            Some("turn-1"),
            Some("call-same"),
        );
        result_b.event_id = "event-4".into();
        result_b.observed_at_unix_ns = 4_000_000_000;
        let projected = page(&[start_a, start_b, result_a, result_b]);
        // Identity alone cannot prove which completion belongs to which
        // concurrent start, so nothing is merged or silently dropped.
        assert_eq!(projected.entries.len(), 4);
        let started = projected
            .entries
            .iter()
            .filter(|entry| entry.result == WorkLogResult::Started)
            .count();
        let failures = projected
            .entries
            .iter()
            .filter(|entry| entry.result == WorkLogResult::Failed)
            .count();
        let successes = projected
            .entries
            .iter()
            .filter(|entry| entry.result == WorkLogResult::Succeeded)
            .count();
        assert_eq!((started, failures, successes), (2, 1, 1));
        for entry in &projected.entries {
            assert_eq!(entry.id.operation_id.as_deref(), Some("call-same"));
            assert!(entry.id.result.is_none());
        }
    }

    #[test]
    fn actions_show_actor_only_in_mixed_scope_and_retry_details_stay_distinct() {
        let mut main_failed = tool_row(1, "shell", "failed", None, Some("turn-1"), Some("call-1"));
        main_failed.event_id = "codex:gen:1:tool-result".into();
        let mut retry = tool_row(
            2,
            "shell",
            "succeeded",
            None,
            Some("turn-1"),
            Some("call-2"),
        );
        retry.event_id = "codex:gen:2:tool-result".into();
        let mut invocation_failed = main_failed.clone();
        invocation_failed.event_id = "codex:gen:1:tool".into();
        invocation_failed.observed_at_unix_ns = 1;
        invocation_failed.kind = ObservationKind::Tool {
            category: "shell".into(),
            result: "started".into(),
            operation: None,
        };
        let mut invocation_retry = retry.clone();
        invocation_retry.event_id = "codex:gen:2:tool".into();
        invocation_retry.observed_at_unix_ns = 2;
        invocation_retry.kind = ObservationKind::Tool {
            category: "shell".into(),
            result: "started".into(),
            operation: None,
        };
        let projected = page(&[invocation_failed, main_failed, invocation_retry, retry]);
        assert_eq!(projected.entries.len(), 2);
        assert_eq!(projected.entries[0].result, WorkLogResult::Failed);
        assert_eq!(projected.entries[1].result, WorkLogResult::Succeeded);
        let first = projected.entries[0]
            .detail
            .as_ref()
            .expect("failed command detail");
        let second = projected.entries[1]
            .detail
            .as_ref()
            .expect("retry command detail");
        assert_eq!(first.event_id, "codex:gen:1:tool");
        assert_eq!(second.event_id, "codex:gen:2:tool");
        assert_ne!(projected.entries[0].id, projected.entries[1].id);
        // Single-actor page omits the Actor column; mixed scope includes it.
        let single = evidence_table(&projected, true);
        assert_eq!(single.spec.columns.len(), 3);
        let mut worker_entry = projected.entries[0].clone();
        worker_entry.actor = WorkActor::Worker {
            display_name: "worker-b".into(),
        };
        worker_entry.id.worker_id = Some("worker-b".into());
        let mut mixed_page = projected.clone();
        mixed_page.entries.push(worker_entry);
        let mixed = evidence_table(&mixed_page, true);
        assert_eq!(mixed.spec.columns[1].0, "Actor");
        assert_eq!(mixed.rows[2].cells[1], "Worker");
    }

    #[test]
    fn list_latest_failed_edit_pass_summary_and_compact_history() {
        let failed = row(
            1,
            ObservationKind::Check {
                category: "cargo test".into(),
                result: "failed".into(),
            },
            None,
            Some("turn-1"),
            Some("check-1"),
        );
        let mut edit = tool_row(
            2,
            "file",
            "succeeded",
            None,
            Some("turn-1"),
            Some("call-edit"),
        );
        edit.kind = ObservationKind::FileEdit(agenturm_kernel::FileEdit {
            added: 4,
            updated: 1,
            deleted: 0,
            moved: 0,
        });
        edit.event_id = "event-edit".into();
        let passed = row(
            3,
            ObservationKind::Check {
                category: "cargo test".into(),
                result: "passed".into(),
            },
            None,
            Some("turn-1"),
            Some("check-2"),
        );
        let page = page(&[failed, edit, passed]);
        assert_eq!(page.entries.len(), 3);
        assert_eq!(page.entries[0].result, WorkLogResult::Failed);
        assert_eq!(page.entries[1].action, WorkLogAction::FileEdit);
        assert_eq!(page.entries[1].label, "Edit · 4 added · 1 updated");
        assert_eq!(page.entries[2].result, WorkLogResult::Passed);
        let latest = page.latest_entry().expect("latest row");
        assert_eq!(latest.result, WorkLogResult::Passed);
        let summary = page.state_summary().expect("state summary");
        assert_eq!(summary.action, "Check · cargo test");
        assert_eq!(summary.result, WorkLogResult::Passed);
        assert!(summary.actor.is_none());
        let line = summary.line();
        assert!(line.contains("Check · cargo test") && line.ends_with("Passed"));
        assert!(!line.contains("Worker") && !line.contains("Main"));
        // The three-step fail -> edit -> pass sequence is chronological in
        // one compact table (no discovery/lifecycle filler rows).
        let table = evidence_table(&page, true);
        assert_eq!(table.rows.len(), 3);
        assert_eq!(table.rows[0].cells[2], "Failed");
        assert_eq!(table.rows[1].cells[1], "Edit · 4 added · 1 updated");
        assert_eq!(table.rows[2].cells[2], "Passed");
        // Bookkeeping-only page has no state summary.
        let empty = self::tests::page(&[lifecycle_row(9, "completed", None, None, Some("turn-1"))]);
        assert!(empty.state_summary().is_none());
    }

    #[test]
    fn detail_fields_for_command_are_conditional_and_keep_target_honest() {
        let mut edit = page(&[tool_row(
            1,
            "file",
            "succeeded",
            None,
            Some("turn-1"),
            Some("call-file"),
        )])
        .entries[0]
            .clone();
        edit.action = WorkLogAction::FileEdit;
        edit.label = "Edit · 1 reported target".into();
        let target = edit.target_field().expect("file edit target state");
        assert_eq!(target.label, "Target");
        assert_eq!(target.value, "Not recorded");
        assert!(!target.value.contains('/'));
        let detail = edit.detail_fields();
        assert!(
            detail
                .iter()
                .all(|field| field.value != "Action" && field.label != "Result")
        );
        assert!(detail.iter().any(|field| field.label == "Verification"));

        let mut command = edit.clone();
        command.action = WorkLogAction::Command;
        command.label = "Shell command".into();
        command.duration_ns = Some(1_250_000_000);
        command.exit_code = Some(101);
        command.detail = None;
        let fields = command.command_detail_fields();
        assert!(
            fields
                .iter()
                .any(|field| field.label == "Command" && field.value == "Shell command")
        );
        assert!(
            fields
                .iter()
                .any(|field| field.label == "Duration" && field.value == "1.2 s")
        );
        assert!(
            fields
                .iter()
                .any(|field| field.label == "Exit code" && field.value == "101")
        );
        let output = fields.iter().find(|field| field.label == "Output").unwrap();
        assert!(output.value.contains("Not retained"));
        assert!(!output.value.contains("Enter"));
        assert!(command.command_reveal().is_none());
        assert!(command.detail_hint().is_none());

        // Absent exit code never appears as zero or Unreported.
        command.exit_code = None;
        let fields = command.command_detail_fields();
        assert!(fields.iter().all(|field| field.label != "Exit code"));
        assert!(
            fields
                .iter()
                .all(|field| !field.value.contains("Unreported"))
        );
    }
}
