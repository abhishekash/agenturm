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

use std::collections::BTreeMap;

use agenturm_kernel::{MetricRow, Observation, ObservationKind, ObservationPosition, ReadSnapshot};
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
    columns: &[("Time", 3), ("Actor", 2), ("Action", 4), ("Result", 2)],
    empty: "No recorded work on this page.",
};

type GroupKey<'a> = (
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
);

/// Project one exact session page. `worker_id = None` on the session means
/// its retained page already scopes the evidence; entries keep their own
/// worker identity regardless.
pub(super) fn project_session(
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

    let mut groups: BTreeMap<GroupKey<'_>, Vec<&Observation>> = BTreeMap::new();
    let mut entries: Vec<WorkLogEntry> = Vec::new();
    let mut standalone: Vec<&Observation> = Vec::new();
    for row in rows {
        if excluded(&row.kind) {
            continue;
        }
        match (
            row.identity.session_id.as_deref(),
            row.identity.operation_id.as_deref(),
        ) {
            (Some(_), Some(operation)) => {
                let key = (
                    row.harness_id.as_str(),
                    row.identity.session_id.as_deref(),
                    row.identity.worker_id.as_deref(),
                    row.identity.turn_id.as_deref(),
                    operation,
                );
                groups.entry(key).or_default().push(row);
            }
            _ => standalone.push(row),
        }
    }
    for group in groups.into_values() {
        for segment in segment_cycles(group) {
            if let Some(entry) = entry_from_segment(&segment, snapshot_id) {
                entries.push(entry);
            }
        }
    }
    for row in standalone {
        if let Some(entry) = entry_from_segment(&[row], snapshot_id) {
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

/// Split one operation group into start/retry cycles. A fresh `started`
/// after an earlier start begins a new attempt, so the latest result can
/// never hide an earlier retry.
fn segment_cycles(mut rows: Vec<&Observation>) -> Vec<Vec<&Observation>> {
    rows.sort_unstable_by_key(|&row| observation_order(row));
    let mut segments = Vec::new();
    let mut current: Vec<&Observation> = Vec::new();
    for row in rows {
        if is_started(row) && current.iter().any(|r| is_started(r)) {
            segments.push(std::mem::take(&mut current));
        }
        current.push(row);
    }
    if !current.is_empty() {
        segments.push(current);
    }
    segments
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
        "succeeded" | "success" | "ok" | "completed" if !is_check => WorkLogResult::Succeeded,
        "completed" => WorkLogResult::Completed,
        "failed" | "failure" | "error" => WorkLogResult::Failed,
        "interrupted" => WorkLogResult::Interrupted,
        "denied" => WorkLogResult::Denied,
        "recorded" => WorkLogResult::Recorded,
        _ => WorkLogResult::Unknown,
    }
}

/// Drop a generic Tool fact when a typed fact from the same native
/// occurrence (same timestamp and result) already carries the operation:
/// one occurrence, one enriched entry.
fn dedup_occurrence<'a>(rows: &[&'a Observation]) -> Vec<&'a Observation> {
    let typed: Vec<(u64, String)> = rows
        .iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::McpCall { result, .. } | ObservationKind::Check { result, .. } => {
                Some((row.observed_at_unix_ns, result.clone()))
            }
            ObservationKind::FileEdit(_) | ObservationKind::FileChange(_) => {
                Some((row.observed_at_unix_ns, "succeeded".to_owned()))
            }
            _ => None,
        })
        .collect();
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
            let generic = result_of(row);
            !typed.iter().any(|(at, result)| {
                *at == row.observed_at_unix_ns && generic.as_ref() == Some(result)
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

    // The terminal row decides the result; a segment with only a start
    // stays Started and is never upgraded to success.
    let terminal = rows
        .iter()
        .rev()
        .copied()
        .find(|row| result_of(row).is_some_and(|raw| raw != "started"));
    if let Some(row) = terminal {
        result = map_result(
            &result_of(row).expect("terminal row has a result"),
            check.is_some() && matches!(row.kind, ObservationKind::Check { .. }),
        );
    } else if rows.iter().any(|row| is_started(row)) {
        result = WorkLogResult::Started;
    }
    if matches!(
        first.kind,
        ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
    ) && terminal.is_none()
    {
        result = WorkLogResult::Recorded;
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
                label = format!(
                    "Permission {} · {} · {}",
                    if allowed { "allowed" } else { "denied" },
                    decision.capability,
                    decision.target
                );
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
                label = format!("Activity · {category}");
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
pub(super) fn evidence_table(page: &WorkLogPage, exact_agent: bool) -> EvidenceTable {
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
                    entry.label.clone(),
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
    let mut context = vec![metric(
        "Work log",
        if exact_agent {
            format!(
                "Agenturm / Work log · {} · chronological retained actions",
                page.agent.heading()
            )
        } else {
            "All agents on this page · s opens the exact agent log".into()
        },
    )];
    if page.coverage.partial {
        context.push(metric(
            "Coverage",
            "Partial page · workers derived from loaded evidence, earlier workers may be missing",
        ));
    }
    context.push(metric(
        "Reading",
        "Retained evidence only · missing detail is named, never inferred",
    ));
    table.context = context;
    table
}

fn entry_details(entry: &WorkLogEntry) -> Vec<MetricRow> {
    let mut details = vec![
        metric("Action", entry.label.clone()),
        metric("Result", entry.result.label()),
    ];
    if let Some(reason) = &entry.result_reason {
        details.push(metric("Reason", reason.clone()));
    }
    match entry.action {
        WorkLogAction::UserRequest => details.push(metric(
            "Prompt",
            "Text not captured in the work log · open Prompts (P) for the verified record",
        )),
        WorkLogAction::FileOperation => {
            details.push(metric("Target", "Not captured · generic file operation"));
        }
        WorkLogAction::FileEdit => {
            details.push(metric("Target", "Not captured in retained metadata"));
            if let Some(counts) = entry.edit_counts {
                details.push(metric("Change", counts.summary()));
            }
            details.push(metric(
                "Verification",
                "Reported by the harness · not verified against disk",
            ));
        }
        WorkLogAction::Command => {
            details.push(metric("Command", "Not captured in retained metadata"));
            details.push(metric("Directory", "Not captured"));
            details.push(metric("Exit code", "Not captured"));
        }
        WorkLogAction::Check => {
            details.push(metric(
                "Check",
                entry
                    .check_category
                    .clone()
                    .unwrap_or_else(|| "Category not captured".into()),
            ));
        }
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
        WorkLogAction::Diagnostic => {
            details.push(metric("Evidence", "Recorded diagnostic"));
        }
    }
    if entry.detail.is_some() {
        details.push(metric(
            "Private detail",
            "Grant required · C command / e edit / M MCP reveal for this operation",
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
                .any(|d| d.label == "Exit code" && d.value == "Not captured")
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
                .any(|d| d.label == "Directory" && d.value == "Not captured")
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
}
