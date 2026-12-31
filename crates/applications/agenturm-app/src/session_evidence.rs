use agenturm_kernel::work_summary::{
    ActionResult, ActionSummary, CheckResult, CoverageReason, CoverageState, OutcomeState,
    OutcomeSummary, ReportedChangesSummary, SummaryValue, VerificationStatus, VerificationSummary,
    WorkActionKind, WorkSummary,
};
use agenturm_kernel::{
    ExtensionId, MetricRow, Observation, ObservationKind, ObservationScope, PaneModel,
    RelationshipKind, Snapshot, SpanTokenUsage, TraceProgress, TraceSpan, format_credits,
    format_reported_cost,
};
use agenturm_ui::{
    EvidenceTable, EvidenceTables, OperationIdentity, OperationRow, OperationTables,
    RecordedSession, SessionView,
};

pub(crate) mod capture_quality;
pub(crate) mod changes;
pub(crate) mod decision_brief;
pub(crate) mod incidents;
pub(crate) mod permissions;
pub(crate) mod summary;
mod table;
pub(super) mod turn_review;
pub(crate) mod verification;
pub(crate) mod work_log;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct SessionPaneIds {
    pub(super) overview: ExtensionId,
    pub(super) details: ExtensionId,
    pub(super) activity: ExtensionId,
    pub(super) mcp: Option<ExtensionId>,
    pub(super) tools: ExtensionId,
    pub(super) tables: OperationTables,
    pub(super) evidence: EvidenceTables,
    pub(super) review: Option<ExtensionId>,
    pub(super) usage: Option<ExtensionId>,
    pub(super) permissions: Option<ExtensionId>,
    pub(super) changes: Option<ExtensionId>,
}

pub(super) struct WorkspacePaneIds {
    pub(super) activity: ExtensionId,
    pub(super) tables: OperationTables,
    pub(super) evidence: EvidenceTables,
    pub(super) mcp: ExtensionId,
    pub(super) findings: ExtensionId,
    pub(super) operations: ExtensionId,
    pub(super) usage: ExtensionId,
    pub(super) traces: ExtensionId,
}

#[derive(Clone, Copy)]
enum ViewScope {
    Workspace,
    Session,
}

/// Safe presentation labels for trace owner/task/provider.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct TraceOwnerContext {
    pub task: Option<String>,
    pub owner: Option<String>,
    pub runtime: Option<String>,
}

pub(super) fn provider_label(source: &str, configured: Option<&str>) -> String {
    agenturm_ui::provider_label_for_source(source, configured)
}

pub(super) fn workspace_provider_labels(
    snapshot: &Snapshot,
    sources: Option<&crate::discovery::SourceAuthority>,
) -> BTreeMap<String, String> {
    snapshot
        .observations
        .iter()
        .map(|row| row.harness_id.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|source| {
            (
                source.to_owned(),
                provider_label(
                    source,
                    sources.and_then(|sources| sources.provider_display_name(source)),
                ),
            )
        })
        .collect()
}

impl TraceOwnerContext {
    fn for_session(session: &RecordedSession) -> Self {
        let task = session
            .task_title
            .as_deref()
            .map(agenturm_ui::human_task_title)
            .map(|title| title.trim().to_owned())
            .filter(|title| !title.is_empty());
        Self {
            task,
            owner: Some(session.display_name().into_owned()),
            runtime: Some(session.provider_label().to_owned()),
        }
    }

    fn context_rows(&self, scope: &str) -> Vec<MetricRow> {
        let mut rows = Vec::new();
        if let Some(task) = &self.task
            && self.owner.as_ref() != Some(task)
        {
            rows.push(metric("Task", task.as_str()));
        }
        if let Some(owner) = &self.owner {
            rows.push(metric("Owner", owner.as_str()));
        }
        if let Some(runtime) = &self.runtime {
            rows.push(metric("Runtime", runtime.as_str()));
        }
        rows.push(metric("Scope", scope));
        rows
    }
}

#[allow(dead_code)]
pub(super) fn add_session_trace_pane(
    snapshot: &mut Snapshot,
    source_id: &str,
    session_id: &str,
) -> (ExtensionId, EvidenceTable) {
    let runtime = provider_label(source_id, None);
    add_session_trace_pane_with_owner(
        snapshot,
        source_id,
        session_id,
        TraceOwnerContext {
            task: None,
            owner: Some(format!("{runtime} session")),
            runtime: Some(runtime),
        },
    )
}

pub(super) fn add_session_trace_pane_for_session(
    snapshot: &mut Snapshot,
    session: &RecordedSession,
) -> (ExtensionId, EvidenceTable) {
    add_session_trace_pane_with_owner(
        snapshot,
        &session.harness_id,
        &session.session_id,
        TraceOwnerContext::for_session(session),
    )
}

fn add_session_trace_pane_with_owner(
    snapshot: &mut Snapshot,
    source_id: &str,
    session_id: &str,
    owner: TraceOwnerContext,
) -> (ExtensionId, EvidenceTable) {
    let own_trace_source = source_id.starts_with("otlp.");
    let evidence: Vec<_> = snapshot
        .observations
        .iter()
        .filter(|row| {
            let target = match &row.kind {
                ObservationKind::TraceSpan(span) => span.target_source_id.as_deref(),
                ObservationKind::TraceProgress(progress) => progress.target_source_id.as_deref(),
                ObservationKind::SpanTokenUsage(usage) => usage.target_source_id.as_deref(),
                _ => return false,
            };
            row.identity.session_id.as_deref() == Some(session_id)
                && if own_trace_source {
                    row.harness_id.as_str() == source_id
                } else {
                    row.harness_id.as_str().starts_with("otlp.") && target == Some(source_id)
                }
        })
        .collect();
    let scope = if own_trace_source {
        "Selected telemetry session"
    } else {
        "Explicit links to the selected session"
    };
    let mut rows = owner.context_rows(scope);
    let (trace_rows, mut table) = trace_presentation(&evidence, ViewScope::Workspace, Some(&owner));
    table.spec.title = "Traces · Selected session";
    table.context = owner.context_rows(scope);
    if !own_trace_source {
        table.spec.empty = "No trace evidence explicitly linked to this session.";
    }
    rows.extend(rows_or_empty(
        trace_rows,
        if own_trace_source {
            "No trace evidence recorded for this session"
        } else {
            "No trace evidence explicitly linked to this session"
        },
    ));
    (
        insert_pane(snapshot, "app.session-traces", "Traces", rows),
        table,
    )
}

#[cfg(test)]
pub(super) fn add_workspace_panes(snapshot: &mut Snapshot) -> WorkspacePaneIds {
    add_workspace_panes_with_providers(snapshot, &BTreeMap::new())
}

pub(super) fn add_workspace_panes_with_providers(
    snapshot: &mut Snapshot,
    providers: &BTreeMap<String, String>,
) -> WorkspacePaneIds {
    let mut evidence: Vec<_> = snapshot.observations.iter().collect();
    evidence.sort_unstable_by_key(|&row| observation_order(row));
    let scope = ViewScope::Workspace;
    // Keep the generic overview contribution intact for API consumers. The
    // cockpit has dedicated event readers for the individual observations.
    let overview_id = ExtensionId::parse("pane.overview").expect("built-in overview");
    if let Some(pane) = snapshot.panes.get_mut(&overview_id) {
        pane.rows.retain(|row| {
            matches!(
                row.label.as_str(),
                "Sessions observed"
                    | "Sources with history"
                    | "Tool observations"
                    | "Check observations"
            )
        });
        let failed = failure_count(&evidence);
        if failed > 0 {
            pane.rows.push(metric(
                "Failure signals",
                format!("{failed} on this page · 2 opens Work log"),
            ));
        }
        if let Some((row, state)) = evidence.iter().rev().find_map(|row| match &row.kind {
            ObservationKind::Lifecycle { state, .. } => Some((*row, state)),
            _ => None,
        }) {
            let runtime = providers
                .get(row.harness_id.as_str())
                .map(String::as_str)
                .unwrap_or("Agent");
            pane.rows.push(metric(
                "Latest state",
                format!("{runtime} · {state} · {}", timestamp(row)),
            ));
        }
    }
    let work_log = work_log::project_workspace(
        &evidence,
        snapshot.history_snapshot_id,
        snapshot.observations_truncated,
    );
    let activity = work_log_rows(&work_log, false);
    let (mcp, calls) = mcp_rows(&evidence, scope);
    let mcp = rows_or_empty(mcp, "No recorded MCP tool observations on this page");
    let findings = rows_or_empty(
        evidence
            .iter()
            .filter(|row| matches!(row.kind, ObservationKind::Diagnostic { .. }))
            .map(|row| activity_row(row, scope))
            .collect(),
        "No recorded diagnostics on this page",
    );
    let (operations, groups) = operation_rows(&evidence);
    let operations = rows_or_empty(operations, "No recorded operation identities on this page");
    let usage = usage_rows(&evidence, scope);
    let (traces, trace_table) =
        trace_presentation_with_providers(&evidence, scope, None, providers);
    let traces = rows_or_empty(traces, "No trace evidence on this page");
    let activity_table = work_log::evidence_table(&work_log, false);
    let findings_table = table::findings(&evidence);
    let usage_table = table::usage(&evidence);
    let mcp = insert_pane(snapshot, "app.workspace-mcp", "MCP", mcp);
    let operations = insert_pane(
        snapshot,
        "app.workspace-operations",
        "Operations",
        operations,
    );
    let activity = insert_pane(snapshot, "app.workspace-activity", "Work log", activity);
    let findings = insert_pane(snapshot, "app.workspace-findings", "Findings", findings);
    let usage = insert_pane(snapshot, "app.workspace-usage", "Usage", usage);
    let traces = insert_pane(snapshot, "app.workspace-traces", "Traces", traces);
    let mut evidence: EvidenceTables = [
        (activity.clone(), activity_table),
        (findings.clone(), findings_table),
        (usage.clone(), usage_table),
    ]
    .into();
    if !trace_table.rows.is_empty() {
        evidence.insert(traces.clone(), trace_table);
    }
    WorkspacePaneIds {
        tables: [(mcp.clone(), calls), (operations.clone(), groups)].into(),
        evidence,
        activity,
        mcp,
        findings,
        operations,
        usage,
        traces,
    }
}

#[cfg(test)]
fn add_session_panes(snapshot: &mut Snapshot, session: &RecordedSession) -> SessionPaneIds {
    let coverage = turn_review::Coverage::for_page(true, snapshot.observations_truncated);
    add_session_panes_for_view(snapshot, session, None, coverage)
}

/// Shared inspector tabs use the same retained page. The dedicated secondary
/// views build their own projections only when requested at that snapshot.
pub(super) fn add_session_panes_for_view(
    snapshot: &mut Snapshot,
    session: &RecordedSession,
    view: Option<SessionView>,
    review_coverage: turn_review::Coverage,
) -> SessionPaneIds {
    let needs = |mode| view.is_none_or(|view| view == mode);
    let source_id = session.harness_id.as_str();
    let session_id = session.session_id.as_str();
    let mut evidence: Vec<_> = snapshot
        .observations
        .iter()
        .filter(|row| {
            row.harness_id.as_str() == source_id
                && row.identity.scope == ObservationScope::Session
                && row.identity.session_id.as_deref() == Some(session_id)
                && session
                    .worker_id
                    .as_ref()
                    .is_none_or(|_| row.identity.worker_id == session.worker_id)
        })
        .collect();
    evidence.sort_unstable_by_key(|&row| observation_order(row));

    let work =
        summary::project_session_summary(session, &evidence, None, snapshot.observations_truncated);
    let mut details =
        session_details_rows(session, &evidence, &work, snapshot.observations_truncated);
    details.extend(declared_worker_rows(&evidence));
    let mut overview = session_overview_rows(session, &evidence, &work);
    if matches!(
        view,
        Some(
            SessionView::Overview
                | SessionView::Details
                | SessionView::Activity
                | SessionView::Tools
        )
    ) {
        let mut chronology = turn_review::CheckChronology::default();
        let mut checks = Vec::new();
        for row in turn_review::chronological(&evidence) {
            match &row.kind {
                ObservationKind::FileChange(_) | ObservationKind::FileEdit(_) => {
                    chronology.change(row.observed_at_unix_ns)
                }
                ObservationKind::Check { category, result } => {
                    chronology.check(row.observed_at_unix_ns);
                    checks.push(format!(
                        "{category} {result} {}",
                        agenturm_ui::work_log::clock_label(row.observed_at_unix_ns)
                    ));
                }
                _ => {}
            }
        }
        if !checks.is_empty() && work.verification.known().is_none() {
            overview.push(metric(
                "Recent checks",
                checks[checks.len().saturating_sub(2)..].join(" · "),
            ));
        }
        if let Some(note) = chronology.note(review_coverage) {
            overview.push(metric("After latest change", note));
        }
    }

    let session_work_log = work_log::project_session(
        &evidence,
        agenturm_ui::WorkAgent {
            source_id: source_id.to_owned(),
            session_id: session_id.to_owned(),
            title: session.task_title.as_ref().map(|title| title.to_string()),
        },
        snapshot.history_snapshot_id,
        snapshot.observations_truncated,
    );
    let activity = work_log_rows(&session_work_log, true);
    let mut tables = OperationTables::new();
    let (operations, groups) = operation_rows(&evidence);
    let mut activity_table = work_log::evidence_table(&session_work_log, true);
    activity_table.spec.empty = "No recorded work for this session on this page.";
    let mcp = needs(SessionView::Mcp).then(|| mcp_rows(&evidence, ViewScope::Session));
    let changes = needs(SessionView::Changes)
        .then(|| changes_presentation(&evidence, snapshot.history_snapshot_id));
    let usage = needs(SessionView::Usage).then(|| {
        (
            usage_rows(&evidence, ViewScope::Session),
            table::usage(&evidence),
        )
    });
    let review =
        needs(SessionView::Review).then(|| review_rows(&evidence, session, review_coverage));
    let permissions = needs(SessionView::Permissions).then(|| permission_rows(&evidence, session));
    let trace_owner = TraceOwnerContext::for_session(session);
    let traces = view
        .is_none()
        .then(|| trace_presentation(&evidence, ViewScope::Session, Some(&trace_owner)));
    // The requested MCP view remains available even if no calls were retained.
    let mcp = mcp.map(|(rows, calls)| {
        let id = insert_pane(snapshot, "app.session-mcp", "MCP", rows);
        tables.insert(id.clone(), calls);
        id
    });
    let tools = insert_pane(
        snapshot,
        "app.session-operations",
        "Operations",
        rows_or_empty(operations, "No recorded tool operations on this page"),
    );
    tables.insert(tools.clone(), groups);
    let activity = insert_pane(snapshot, "app.session-activity", "Work log", activity);
    let mut evidence_tables = EvidenceTables::from([(activity.clone(), activity_table)]);
    let usage = usage.map(|(rows, table)| {
        let id = insert_pane(snapshot, "app.session-usage", "Usage", rows);
        evidence_tables.insert(id.clone(), table);
        id
    });
    let changes = changes.map(|(rows, table)| {
        let id = insert_pane(snapshot, "app.session-changes", "Changes", rows);
        evidence_tables.insert(id.clone(), table);
        id
    });
    let review = review.map(|rows| insert_pane(snapshot, "app.session-review", "Review", rows));
    if let Some((traces, trace_table)) = traces
        && !traces.is_empty()
    {
        let id = insert_pane(snapshot, "app.session-traces", "Traces", traces);
        if !trace_table.rows.is_empty() {
            evidence_tables.insert(id, trace_table);
        }
    }
    SessionPaneIds {
        tables,
        evidence: evidence_tables,
        overview: insert_pane(
            snapshot,
            "app.session-overview",
            "Session overview",
            overview,
        ),
        details: insert_pane(snapshot, "app.session-details", "Session details", details),
        activity,
        mcp,
        tools,
        review,
        usage,
        permissions: permissions
            .map(|rows| insert_pane(snapshot, "app.session-permissions", "Permissions", rows)),
        changes,
    }
}

fn changes_presentation(
    evidence: &[&Observation],
    snapshot_id: agenturm_kernel::ReadSnapshot,
) -> (Vec<MetricRow>, EvidenceTable) {
    use crate::session_evidence::changes::facts::{
        RecordedFileAction, inventory_observations,
    };
    use crate::session_evidence::changes::group::group_changes;
    use agenturm_ui::changes::list::{
        ChangeList, ChangeOperation, ChangeRow, ChangeScope, LineDelta,
    };
    let inventory = inventory_observations(evidence, Some(snapshot_id));
    let scopes = group_changes(&inventory);
    let mut rows = Vec::new();
    let mut metrics = Vec::new();
    let operation = |action: RecordedFileAction| match action {
        RecordedFileAction::Report => ChangeOperation::ReportedEdit,
        RecordedFileAction::Read => ChangeOperation::Read,
        RecordedFileAction::Write => ChangeOperation::Write,
        RecordedFileAction::Edit => ChangeOperation::Edit,
        RecordedFileAction::Create => ChangeOperation::Create,
        RecordedFileAction::Delete => ChangeOperation::Delete,
        RecordedFileAction::Patch => ChangeOperation::Patch,
        RecordedFileAction::Rename => ChangeOperation::Rename,
        RecordedFileAction::Move => ChangeOperation::Move,
        RecordedFileAction::Checkout => ChangeOperation::Checkout,
        RecordedFileAction::Commit => ChangeOperation::Commit,
        RecordedFileAction::WorkspaceRevision => ChangeOperation::WorkspaceRevision,
        RecordedFileAction::Unknown => ChangeOperation::Unknown,
    };
    for scope in scopes {
        let change_scope = ChangeScope {
            source: scope.scope.source_id.clone().unwrap_or_default(),
            session: scope.scope.session_id.clone().unwrap_or_default(),
            worker: scope.scope.worker_id.clone(),
        };
        for group in &scope.paths {
            let attempt = &group.attempts[0];
            let scope_key = format!(
                "{}:{}:{}",
                change_scope.source,
                change_scope.session,
                change_scope.worker.as_deref().unwrap_or("main")
            );
            let attempts = group
                .attempts
                .iter()
                .map(|fact| {
                    format!(
                        "{}:{}",
                        fact.identity.event_id().unwrap_or("event"),
                        fact.identity.revision().unwrap_or(0)
                    )
                })
                .collect::<Vec<_>>();
            let rename = group
                .renames
                .first()
                .map(|pair| (pair.from.clone(), pair.to.clone()));
            rows.push(ChangeRow {
                id: format!("{scope_key}:{}", group.path),
                scope: change_scope.clone(),
                path: Some(group.path.clone()),
                operation: operation(attempt.action),
                line_delta: None::<LineDelta>,
                attempts,
                rename,
            });
        }
        for (index, fact) in scope.activity_without_paths.iter().enumerate() {
            let scope_key = format!(
                "{}:{}:{}",
                change_scope.source,
                change_scope.session,
                change_scope.worker.as_deref().unwrap_or("main")
            );
            rows.push(ChangeRow {
                id: format!(
                    "{scope_key}:activity:{}:{index}",
                    fact.identity.event_id().unwrap_or("event")
                ),
                scope: change_scope.clone(),
                path: None,
                operation: operation(fact.action),
                line_delta: None,
                attempts: vec![format!(
                    "{}:{}",
                    fact.identity.event_id().unwrap_or("event"),
                    fact.identity.revision().unwrap_or(0)
                )],
                rename: None,
            });
        }
    }
    let list = ChangeList::new(rows);
    let labels = list.display_labels();
    let table_rows = list
        .rows()
        .iter()
        .map(|row| {
            let label = labels
                .get(&row.id)
                .cloned()
                .unwrap_or_else(|| row.path_label());
            let mut cells = vec![label, row.operation.label().to_owned()];
            if let Some(delta) = row.line_delta {
                cells.push(delta.label());
            }
            let details = row
                .detail_rows()
                .into_iter()
                .map(|(label, value)| metric(label, value))
                .collect();
            agenturm_ui::EvidenceRow { cells, details }
        })
        .collect::<Vec<_>>();
    if table_rows.is_empty() {
        metrics.push(metric(
            "Changes",
            "No recorded file change evidence for this session",
        ));
    } else {
        for row in list.rows() {
            let label = labels
                .get(&row.id)
                .cloned()
                .unwrap_or_else(|| row.path_label());
            metrics.push(metric(
                row.operation.label(),
                format!(
                    "{label} · {}",
                    row.scope
                        .worker
                        .as_deref()
                        .filter(|worker| !worker.is_empty())
                        .map_or_else(
                            || format!("{} · main agent", row.scope.session),
                            |worker| format!("{} · worker {worker}", row.scope.session),
                        )
                ),
            ));
        }
    }
    let spec = agenturm_ui::EvidenceSpec {
        title: "Changes",
        inspector: "Change detail",
        columns: &[("Path", 5), ("Operation", 3), ("Lines", 2)],
        empty: "No recorded file change evidence for this session.",
    };
    (metrics, spec.table(table_rows))
}

fn permission_rows(evidence: &[&Observation], session: &RecordedSession) -> Vec<MetricRow> {
    use agenturm_ui::{PermissionEventKind, RequestProof, WorkAnchor};
    let events = permissions::project(
        evidence,
        &WorkAnchor::from(session),
        None,
        &RequestProof {
            snapshot_id: session.snapshot_id,
            history_identity: session.history_identity.clone(),
        },
    );
    let mut rows = vec![metric(
        "Allowed now",
        "Unknown · no authoritative effective-permission snapshot is recorded",
    )];
    let decisions = events
        .iter()
        .filter(|event| event.kind == PermissionEventKind::Decision)
        .count();
    let requests = events
        .iter()
        .filter(|event| event.kind == PermissionEventKind::Request)
        .count();
    rows.push(metric(
        "Decision history",
        if decisions == 0 {
            "Grant history unavailable for this session".to_owned()
        } else {
            format!("{decisions} recorded decisions")
        },
    ));
    if requests != 0 {
        rows.push(metric("Observed requests", format!("{requests} observed")));
    }
    rows.extend(events.into_iter().map(|event| {
        let fields = event
            .fields
            .into_iter()
            .map(|field| field.value)
            .collect::<Vec<_>>()
            .join(" · ");
        metric(&event.label, fields)
    }));
    rows.push(metric(
        "Current-state note",
        "A decision records one event; it does not prove a grant is still active",
    ));
    rows
}

pub(super) fn scope_label(scope: agenturm_kernel::permission::PermissionScope) -> &'static str {
    use agenturm_kernel::permission::PermissionScope;
    match scope {
        PermissionScope::Once => "once",
        PermissionScope::Session => "session scope",
        PermissionScope::Worker => "worker scope",
        PermissionScope::Project => "project scope",
        PermissionScope::Unknown => "scope unknown",
    }
}

/// Review rows for one exact recorded turn, scoped to the pinned source,
/// session and worker. Session-level observations have no exact turn proof.
pub(super) fn turn_review_rows(
    snapshot: &Snapshot,
    turn: &agenturm_ui::RecordedTurn,
    task: Option<&str>,
    coverage: turn_review::Coverage,
) -> (
    Vec<MetricRow>,
    EvidenceTable,
    agenturm_ui::TurnReviewTargets,
) {
    use agenturm_ui::{EvidenceRow, EvidenceSpec, TurnReviewTargets};
    let evidence: Vec<_> = snapshot
        .observations
        .iter()
        .filter(|row| {
            row.harness_id.as_str() == turn.harness_id
                && row.identity.scope == ObservationScope::Session
                && row.identity.session_id.as_deref() == Some(turn.session_id.as_str())
                && row.identity.worker_id == turn.worker_id
                && row.identity.turn_id.as_deref() == Some(turn.turn_id.as_str())
        })
        .collect();
    let review = turn_review::project(&evidence, coverage);
    let mut context = Vec::new();
    if let Some(task) = task {
        context.push(metric("Task", task));
    }
    let outcome = if matches!(coverage, turn_review::Coverage::Historical) {
        "Current outcome unavailable from this reader".into()
    } else {
        review
            .reported_state
            .unwrap_or_else(|| "No terminal outcome on this page".into())
    };
    let observed = evidence
        .iter()
        .map(|row| row.observed_at_unix_ns)
        .max()
        .unwrap_or(0)
        .max(turn.observed_at_unix_ns);
    context.extend([
        metric("Reported state", outcome),
        metric("Checks and edits", review.summary),
        metric(
            "Coverage",
            coverage
                .note()
                .unwrap_or("Recorded turn only · unrecorded work is unknown"),
        ),
        metric("Turn observed", timestamp_at(observed)),
    ]);
    let spec = EvidenceSpec {
        title: "Review · exact turn",
        inspector: "Selected review evidence",
        columns: &[("Event", 14), ("Recorded evidence", 42)],
        empty: "No checks, edits or other review evidence retained on this page.",
    };
    let mut rows = context.clone();
    let mut targets = TurnReviewTargets {
        selected: review.selected,
        events: Vec::new(),
    };
    let entries = review
        .entries
        .into_iter()
        .map(|entry| {
            targets.events.push((entry.event_id, entry.revision));
            rows.push(metric(entry.kind, entry.label.clone()));
            EvidenceRow {
                cells: vec![entry.kind.into(), entry.label],
                details: entry.metadata,
            }
        })
        .collect();
    let mut table = spec.table(entries);
    table.context = context;
    (rows, table, targets)
}

/// Overview leads with what needs action, recent work, reported edits,
/// relevant checks and outcome drawn from the shared E01-E04 work summary.
/// Identity, provenance, clocks and raw diagnostics stay in Details; a missing
/// value is labelled as unknown, never invented and never an all-clear.
fn session_overview_rows(
    session: &RecordedSession,
    evidence: &[&Observation],
    work: &WorkSummary,
) -> Vec<MetricRow> {
    let mut rows = Vec::new();
    if let SummaryValue::Known(pending) | SummaryValue::Partial(pending) = &work.pending_request {
        let mut value = match pending.kind {
            Some(agenturm_kernel::native_review::NativeRequestKind::Approval) => {
                "Approval requested".to_owned()
            }
            Some(agenturm_kernel::native_review::NativeRequestKind::UserInput) => {
                "Input requested".to_owned()
            }
            None => "Request recorded".to_owned(),
        };
        if pending.seen == Some(false) {
            value.push_str(" · unseen");
        }
        rows.push(metric("Needs action", value));
    }
    if let Some(failure) = overview_failure(work, session, evidence) {
        rows.push(metric("Failure", failure));
    }
    if let Some(action) = work.latest_action.known()
        && !(action.kind == WorkActionKind::Lifecycle && work.outcome.known().is_some())
    {
        rows.push(metric("Recent work", action_overview(action)));
    }
    if let Some(changes) = work.reported_changes.known() {
        rows.push(metric("Reported edits", reported_changes_overview(changes)));
    }
    if let Some(verification) = work.verification.known() {
        rows.push(metric("Checks", verification_overview(verification)));
    }
    if let Some(outcome) = work.outcome.known() {
        rows.push(metric("Outcome", outcome_overview(outcome)));
    }
    if rows.is_empty() {
        rows.push(metric("Work", "No recorded work on this page"));
    }
    if let Some(warning) = coverage_warning(work) {
        rows.push(metric("Coverage", warning));
    }
    rows.push(metric(
        "Open",
        "s Work log · Ctrl+R Review · t Traces · u Usage · P Prompts",
    ));
    rows
}

fn overview_failure(
    work: &WorkSummary,
    session: &RecordedSession,
    evidence: &[&Observation],
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(outcome) = work.outcome.known()
        && matches!(
            outcome.state,
            OutcomeState::Failed | OutcomeState::Interrupted
        )
    {
        let state = match outcome.state {
            OutcomeState::Failed => "failed",
            OutcomeState::Interrupted => "interrupted",
            _ => unreachable!(),
        };
        let mut value = format!("Agent turn {state}");
        if let Some(reason) = outcome.reason_code.as_deref() {
            let detail = failure_reason_detail(state, reason);
            if !detail.is_empty() {
                value.push_str(" · ");
                value.push_str(&detail);
            }
        }
        parts.push(value);
    }
    if let Some(verification) = work.verification.known()
        && verification.status == VerificationStatus::Failed
    {
        let failed = latest_check_categories(verification, |result| result == CheckResult::Failed);
        if failed.is_empty() {
            parts.push("Verification failed".into());
        } else {
            parts.push(format!("Check failed · {}", failed.join(", ")));
        }
    }
    if parts.is_empty()
        && let Some(diagnostic) = evidence.iter().rev().find(|row| {
            matches!(
                &row.kind,
                ObservationKind::Diagnostic { severity, .. } if severity == "error"
            )
        })
        && let ObservationKind::Diagnostic { code, .. } = &diagnostic.kind
    {
        parts.push(format!("Diagnostic error · {code}"));
    }
    if parts.is_empty()
        && let Some(state) = session.state.as_deref()
        && matches!(state, "failed" | "interrupted")
    {
        let mut value = format!("Recorded session {state}");
        if let Some(reason) = session.reason.as_deref() {
            let detail = failure_reason_detail(state, reason);
            if !detail.is_empty() {
                value.push_str(" · ");
                value.push_str(&detail);
            }
        }
        parts.push(value);
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn failure_reason_detail(state: &str, reason: &str) -> String {
    let rendered = lifecycle(state, Some(reason));
    let prefix = format!("{state} · ");
    rendered
        .strip_prefix(&prefix)
        .unwrap_or(&rendered)
        .to_owned()
}

fn latest_check_categories(
    verification: &VerificationSummary,
    matches_result: impl Fn(CheckResult) -> bool,
) -> Vec<String> {
    let mut latest: BTreeMap<&str, CheckResult> = BTreeMap::new();
    for check in &verification.checks {
        latest.insert(check.category.as_str(), check.result);
    }
    latest
        .into_iter()
        .filter(|(_, result)| matches_result(*result))
        .map(|(category, _)| category.to_owned())
        .collect()
}

fn action_overview(action: &ActionSummary) -> String {
    let result = match action.result {
        ActionResult::Started => Some("started"),
        ActionResult::Succeeded => Some("succeeded"),
        ActionResult::Passed => Some("passed"),
        ActionResult::Failed => Some("failed"),
        ActionResult::Interrupted => Some("interrupted"),
        ActionResult::Completed => Some("completed"),
        ActionResult::Denied => Some("denied"),
        ActionResult::Recorded => None,
        ActionResult::Unknown => Some("result unknown"),
    };
    match result {
        Some(result) if !action.label.to_ascii_lowercase().contains(result) => {
            format!("{} · {result}", action.label)
        }
        _ => action.label.clone(),
    }
}

fn summary_count(value: &SummaryValue<u64>) -> String {
    match value {
        SummaryValue::Known(value) => value.to_string(),
        SummaryValue::Partial(value) => format!("at least {value}"),
        SummaryValue::Unknown
        | SummaryValue::Absent
        | SummaryValue::Withheld
        | SummaryValue::NotApplicable => "unknown".to_owned(),
    }
}

fn summary_count_present(value: &SummaryValue<u64>) -> bool {
    matches!(value, SummaryValue::Known(_) | SummaryValue::Partial(_))
}

fn reported_changes_overview(changes: &ReportedChangesSummary) -> String {
    let mut parts = Vec::new();
    let has_edit_fields = [
        &changes.added,
        &changes.updated,
        &changes.deleted,
        &changes.moved,
    ]
    .into_iter()
    .any(summary_count_present);
    if has_edit_fields {
        parts.push(format!(
            "reported edit · added {} · updated {} · deleted {} · moved {}",
            summary_count(&changes.added),
            summary_count(&changes.updated),
            summary_count(&changes.deleted),
            summary_count(&changes.moved),
        ));
    }
    if summary_count_present(&changes.reported_targets) {
        let targets = summary_count(&changes.reported_targets);
        let singular = matches!(
            &changes.reported_targets,
            SummaryValue::Known(1) | SummaryValue::Partial(1)
        );
        let suffix = if singular { "" } else { "s" };
        parts.push(format!("{targets} reported target{suffix}"));
    }
    if parts.is_empty() && !changes.records.is_empty() {
        parts.push("file operation reported · target and edit details unknown".into());
    }
    if parts.is_empty() {
        return "file changes reported · details unknown".into();
    }
    parts.push("write unverified".into());
    parts.join(" · ")
}

fn verification_overview(verification: &VerificationSummary) -> String {
    match verification.status {
        VerificationStatus::Failed => {
            let failed =
                latest_check_categories(verification, |result| result == CheckResult::Failed);
            if failed.is_empty() {
                "Failed · verification failed".into()
            } else {
                format!("Failed · {}", failed.join(", "))
            }
        }
        VerificationStatus::Stale => {
            let passed =
                latest_check_categories(verification, |result| result == CheckResult::Passed);
            if passed.is_empty() {
                "Stale · run checks again after the latest change".into()
            } else {
                format!(
                    "Stale · run {} again after the latest change",
                    passed.join(", ")
                )
            }
        }
        VerificationStatus::Unknown => "Unknown · check result or ordering not established".into(),
        VerificationStatus::Passed => {
            let passed =
                latest_check_categories(verification, |result| result == CheckResult::Passed);
            let mut value = if passed.is_empty() {
                "Passed".into()
            } else {
                format!("Passed · {}", passed.join(", "))
            };
            if let SummaryValue::Known(failed) | SummaryValue::Partial(failed) =
                &verification.failed_checks
                && *failed > 0
            {
                value.push_str(" · earlier failure recorded");
            }
            value
        }
    }
}

fn outcome_overview(outcome: &OutcomeSummary) -> String {
    let mut value = match outcome.state {
        OutcomeState::Running => "Agent running",
        OutcomeState::Completed => "Agent completed",
        OutcomeState::Failed => "Agent failed",
        OutcomeState::Interrupted => "Agent interrupted",
        OutcomeState::Paused => "Agent paused",
        OutcomeState::Unknown => "Agent outcome unknown",
    }
    .to_owned();
    if let Some(reason) = outcome.reason_code.as_deref() {
        value.push_str(" · ");
        value.push_str(reason);
    }
    value
}

fn coverage_warning(work: &WorkSummary) -> Option<String> {
    let coverage = &work.evidence_coverage;
    match coverage.state {
        CoverageState::Complete | CoverageState::NotApplicable => None,
        CoverageState::Unknown => {
            Some("Unknown · evidence coverage could not be established".into())
        }
        CoverageState::Withheld => Some("Withheld · evidence is not disclosed here".into()),
        CoverageState::Partial => {
            let mut reasons = Vec::new();
            for reason in &coverage.reasons {
                match reason {
                    CoverageReason::EarlierObservationsOmitted => {
                        reasons.push("earlier observations omitted");
                    }
                    CoverageReason::CollectionLimitReached => {
                        reasons.push("retained records are incomplete");
                    }
                    CoverageReason::PendingStatusUnknown => {
                        reasons.push("pending request status unknown");
                    }
                }
            }
            if reasons.is_empty() {
                reasons.push("retained evidence is incomplete");
            }
            Some(format!(
                "Partial · {} · unrecorded work is unknown",
                reasons.join("; ")
            ))
        }
    }
}

fn checks_summary(evidence: &[&Observation]) -> String {
    let checks = evidence
        .iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::Check { category, result } => Some((row, category, result)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if checks.is_empty() {
        return "No checks on this page".into();
    }
    let failed = checks
        .iter()
        .filter(|(_, _, result)| *result == "failed")
        .count();
    let latest = checks
        .iter()
        .rev()
        .take(2)
        .map(|(row, category, result)| format!("{category} {result} ({})", timestamp(row)))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "{} check{} · {failed} failed · latest {latest}",
        checks.len(),
        if checks.len() == 1 { "" } else { "s" }
    )
}

fn edits_summary(evidence: &[&Observation]) -> String {
    let edits = evidence
        .iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::FileEdit(edit) => Some(edit),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut parts = Vec::new();
    if !edits.is_empty() {
        let added: u32 = edits.iter().map(|edit| u32::from(edit.added)).sum();
        let updated: u32 = edits.iter().map(|edit| u32::from(edit.updated)).sum();
        let deleted: u32 = edits.iter().map(|edit| u32::from(edit.deleted)).sum();
        let moved: u32 = edits.iter().map(|edit| u32::from(edit.moved)).sum();
        parts.push(format!(
            "{} edit record{} · +{added} ~{updated} -{deleted} moved {moved}",
            edits.len(),
            if edits.len() == 1 { "" } else { "s" }
        ));
    }
    // FileChange names targets in a recorded invocation, not verified disk writes.
    let changes = evidence.iter().filter_map(|row| match &row.kind {
        ObservationKind::FileChange(change) => Some(u32::from(change.files)),
        _ => None,
    });
    let (records, targets) = changes.fold((0, 0), |(n, files), count| (n + 1, files + count));
    if records != 0 {
        parts.push(format!(
            "{records} file-change record{} · {targets} reported target{}",
            if records == 1 { "" } else { "s" },
            if targets == 1 { "" } else { "s" }
        ));
    }
    if parts.is_empty() {
        "No file edits on this page".into()
    } else {
        parts.join(" · ")
    }
}

fn failure_count(evidence: &[&Observation]) -> usize {
    let mut failures = 0;
    for row in evidence {
        match &row.kind {
            ObservationKind::Lifecycle { state, .. }
                if matches!(state.as_str(), "failed" | "interrupted") =>
            {
                failures += 1
            }
            ObservationKind::Check { result, .. } if result == "failed" => failures += 1,
            ObservationKind::Diagnostic { severity, .. } if severity == "error" => failures += 1,
            _ => {}
        }
    }
    failures
}

fn failures_summary(evidence: &[&Observation]) -> String {
    let failures = failure_count(evidence);
    if failures == 0 {
        "No failures recorded on this page".into()
    } else {
        format!(
            "{failures} recorded failure signal{} on this page · open Work log or Review for exact evidence",
            if failures == 1 { "" } else { "s" }
        )
    }
}

fn usage_summary(evidence: &[&Observation]) -> String {
    // Track how many records supplied each counter. Missing is neither zero
    // nor permission to infer the total from a different set of counters.
    let mut counters = [(0u128, 0usize); 5];
    let mut add = |values: [Option<u64>; 5]| {
        for ((sum, reported), value) in counters.iter_mut().zip(values) {
            if let Some(n) = value {
                *sum += u128::from(n);
                *reported += 1;
            }
        }
    };
    let mut tokens = 0usize;
    let mut credits = 0u64;
    let mut costs = 0usize;
    for row in evidence {
        match &row.kind {
            ObservationKind::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                total_tokens,
            } => {
                tokens += 1;
                add([
                    *input_tokens,
                    *output_tokens,
                    *cache_read_tokens,
                    *cache_write_tokens,
                    *total_tokens,
                ]);
            }
            ObservationKind::SpanTokenUsage(usage) => {
                tokens += 1;
                add([
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cache_read_input_tokens,
                    usage.cache_write_input_tokens,
                    usage.total_tokens,
                ]);
            }
            ObservationKind::CreditUsage { nanocredits } => credits += nanocredits,
            ObservationKind::ReportedCost(_) => costs += 1,
            _ => {}
        }
    }
    if tokens == 0 && costs == 0 && credits == 0 {
        return "No usage recorded on this page".into();
    }
    let mut value = format!(
        "{tokens} token record{}",
        if tokens == 1 { "" } else { "s" }
    );
    for (label, (sum, reported)) in ["in", "out", "cache read", "write", "total"]
        .into_iter()
        .zip(counters)
    {
        let count = if reported == 0 {
            "unreported".into()
        } else if reported < tokens {
            format!("{sum} ({reported}/{tokens} records)")
        } else {
            sum.to_string()
        };
        value.push_str(&format!(" · {label} {count}"));
    }
    if credits > 0 {
        value.push_str(&format!(" · {} credits", format_credits(credits)));
    }
    if costs > 0 {
        value.push_str(&format!(
            " · {costs} reported cost record{}",
            if costs == 1 { "" } else { "s" }
        ));
    }
    value.push_str(" · unreported fields stay unknown");
    value
}

/// Details keeps exact identity, provenance, collection status, lifecycle
/// clocks and technical counts separate from the Overview summary. Unknown
/// values are named explicitly.
fn session_details_rows(
    session: &RecordedSession,
    evidence: &[&Observation],
    work: &WorkSummary,
    truncated: bool,
) -> Vec<MetricRow> {
    let mut rows = vec![
        metric("Source", session.harness_id.as_str()),
        metric("Session", session.session_id.as_str()),
        metric(
            "Worker",
            session.worker_id.as_deref().unwrap_or("Unreported"),
        ),
        metric(
            "Task title",
            session
                .task_title
                .as_deref()
                .map(agenturm_ui::human_task_title)
                .unwrap_or("Unreported"),
        ),
        metric("Display name", session.display_name().into_owned()),
        metric("Provider", session.provider_label()),
        metric(
            "Project",
            session
                .project_path
                .as_deref()
                .unwrap_or("No recorded project"),
        ),
        metric(
            "Project source",
            session.project_origin.map_or(
                "No recorded project provenance",
                |origin| match origin {
                    agenturm_ui::ProjectOrigin::OperatorTaskWorkspace => "Operator task workspace",
                    agenturm_ui::ProjectOrigin::NativeRecordedWorkspace => {
                        "Native session workspace"
                    }
                },
            ),
        ),
    ];
    if let Some(context) = &session.native_context {
        for (label, value) in [
            ("Agent name", context.agent_name.as_deref()),
            ("Agent role", context.agent_role.as_deref()),
            ("Agent path", context.agent_path.as_deref()),
            ("Model provider", context.model_provider.as_deref()),
            ("Last recorded activity", context.last_activity.as_deref()),
        ] {
            rows.push(metric(label, value.unwrap_or("Unreported")));
        }
    } else {
        rows.push(metric("Native context", "Not reported for this source"));
    }
    rows.push(metric(
        "Parent session",
        session
            .parent_session_id
            .as_deref()
            .unwrap_or("No recorded parent"),
    ));
    rows.push(metric(
        "Relationship",
        session
            .relationship_kind
            .map_or("No relationship recorded", RelationshipKind::as_str),
    ));
    rows.push(metric(
        "Recorded state",
        session.state.as_deref().unwrap_or("Unknown"),
    ));
    if session.state.as_deref() == Some("failed")
        && let Some(failure) = session
            .reason
            .as_deref()
            .and_then(agenturm_kernel::provider_failure::ProviderHttpFailure::from_reason)
    {
        rows.push(metric("Recorded reason", failure.to_string()));
        if let Some(delay) = failure.reported_delay() {
            rows.push(metric("Provider report", delay));
        }
    } else {
        rows.push(metric(
            "Recorded reason",
            session.reason.as_deref().unwrap_or("No reason recorded"),
        ));
    }
    rows.push(metric(
        "Last recorded update",
        timestamp_at(session.updated_at_unix_ns),
    ));
    if let Some(latest) = evidence.last() {
        rows.push(metric("Latest observation", timestamp(latest)));
    } else {
        rows.push(metric("Latest observation", "No observation on this page"));
    }
    rows.push(metric(
        "Latest turn evidence",
        latest_turn_clock(work, evidence),
    ));
    rows.push(metric("Latest action evidence", latest_action_clock(work)));
    rows.push(metric(
        "Recorded turns on page",
        recorded_turns_text(work, evidence),
    ));
    rows.push(metric(
        "Review evidence",
        format!(
            "sequence {} · {} retained observations",
            session.review_version.receipt_sequence, session.review_version.retained_observations
        ),
    ));
    rows.push(metric(
        "Review state",
        if !session.review_status_known {
            "Unknown"
        } else if session.reviewed {
            "Reviewed for this record"
        } else {
            "Not reviewed for this record"
        },
    ));
    rows.push(metric("Snapshot", session.snapshot_id.to_string()));
    rows.push(metric(
        "History identity",
        session
            .history_identity
            .as_deref()
            .unwrap_or("History identity unreported"),
    ));
    let unseen = session
        .pending_requests
        .iter()
        .filter(|request| !request.seen)
        .count();
    rows.push(metric(
        "Pending requests",
        if session.pending_requests.is_empty() {
            "None recorded".to_owned()
        } else {
            format!(
                "{} recorded · {unseen} unseen",
                session.pending_requests.len()
            )
        },
    ));
    rows.push(metric(
        "Collection",
        if truncated {
            "Loaded page · earlier observations are available"
        } else {
            "Latest loaded page · no earlier observations on this read"
        },
    ));
    rows.push(metric(
        "Capture policy",
        "Not reported in this roster projection · content actions still require a current grant",
    ));
    rows.push(metric("Checks", checks_summary(evidence)));
    rows.push(metric("File edits", edits_summary(evidence)));
    rows.push(metric("Usage coverage", usage_summary(evidence)));
    rows.push(metric("Diagnostics", failures_summary(evidence)));
    rows
}

fn latest_turn_clock(work: &WorkSummary, evidence: &[&Observation]) -> String {
    if let Some(fact) = work
        .turn_worker
        .known()
        .and_then(|turn| turn.latest_evidence.known())
    {
        return fact
            .observed_at_unix_ns
            .map(timestamp_at)
            .unwrap_or_else(|| "Time unavailable".into());
    }
    if let Some(row) = evidence
        .iter()
        .rev()
        .find(|row| turn_identity(row).is_some())
    {
        return timestamp(row);
    }
    "No turn evidence on this page".into()
}

fn latest_action_clock(work: &WorkSummary) -> String {
    let Some(action) = work.latest_action.known() else {
        return "No recorded work on this page".into();
    };
    let time = action
        .fact
        .observed_at_unix_ns
        .map(timestamp_at)
        .unwrap_or_else(|| "Time unavailable".into());
    format!("{} · {time}", action_overview(action))
}

fn recorded_turns_text(work: &WorkSummary, evidence: &[&Observation]) -> String {
    if let Some(turn) = work.turn_worker.known() {
        match &turn.recorded_turns {
            SummaryValue::Known(count) => return count.to_string(),
            SummaryValue::Partial(count) => return format!("at least {count} (partial)"),
            _ => {}
        }
    }
    evidence
        .iter()
        .filter_map(|row| turn_identity(row))
        .collect::<BTreeSet<_>>()
        .len()
        .to_string()
}

fn declared_worker_rows(evidence: &[&Observation]) -> Vec<MetricRow> {
    let declarations = evidence
        .iter()
        .filter_map(|row| {
            let ObservationKind::WorkerSpawn(spawn) = &row.kind else {
                return None;
            };
            Some((
                spawn.child_worker_id.as_str(),
                row.identity.worker_id.as_deref(),
                row.identity.turn_id.as_deref()?,
                row.identity.operation_id.as_deref()?,
            ))
        })
        .collect::<BTreeSet<_>>();
    if declarations.is_empty() {
        return Vec::new();
    }
    let distinct_children = declarations
        .iter()
        .map(|(child, _, _, _)| *child)
        .collect::<BTreeSet<_>>()
        .len();
    let mut rows = vec![metric(
        "Declared child workers on page",
        distinct_children.to_string(),
    )];
    rows.extend(declarations.into_iter().map(|(_, parent, _, _)| {
        metric(
            "Declared child worker",
            if parent.is_some() {
                "Parent worker recorded"
            } else {
                "Parent worker unreported"
            },
        )
    }));
    rows
}

pub(super) fn insert_pane(
    snapshot: &mut Snapshot,
    base: &str,
    title: &str,
    rows: Vec<MetricRow>,
) -> ExtensionId {
    let id = std::iter::once(base.to_owned())
        .chain((1usize..).map(|suffix| format!("{base}.{suffix}")))
        .map(|candidate| ExtensionId::parse(candidate).expect("built-in session pane ID is valid"))
        .find(|candidate| !snapshot.panes.contains_key(candidate))
        .expect("snapshot has a finite number of panes");
    snapshot.panes.insert(
        id.clone(),
        PaneModel {
            title: title.into(),
            rows,
        },
    );
    id
}

fn observation_order(row: &Observation) -> (u64, &str, &str, u32) {
    (
        row.observed_at_unix_ns,
        row.harness_id.as_str(),
        row.event_id.as_str(),
        row.revision,
    )
}

type TurnIdentity<'a> = (Option<&'a str>, &'a str);
type TurnEndings<'a> = BTreeMap<TurnIdentity<'a>, (&'a str, Option<&'a str>)>;

fn turn_identity(row: &Observation) -> Option<TurnIdentity<'_>> {
    Some((
        row.identity.worker_id.as_deref(),
        row.identity.turn_id.as_deref()?,
    ))
}

fn turn_end(row: &Observation) -> Option<(&Observation, &str, Option<&str>)> {
    turn_identity(row)?;
    match &row.kind {
        ObservationKind::Lifecycle { state, reason_code }
            if matches!(state.as_str(), "completed" | "interrupted" | "failed") =>
        {
            Some((row, state, reason_code.as_deref()))
        }
        _ => None,
    }
}

fn recorded_turn_endings<'a>(evidence: &[&'a Observation]) -> TurnEndings<'a> {
    evidence
        .iter()
        .filter_map(|row| {
            let (row, state, reason) = turn_end(row)?;
            Some((turn_identity(row)?, (state, reason)))
        })
        .collect()
}

fn review_rows(
    evidence: &[&Observation],
    session: &RecordedSession,
    coverage: turn_review::Coverage,
) -> Vec<MetricRow> {
    let mut evidence = turn_review::chronological(evidence);
    if let Some(worker) = session.worker_id.as_deref() {
        evidence.retain(|row| row.identity.worker_id.as_deref() == Some(worker));
    }
    let turn_endings = recorded_turn_endings(&evidence);
    let recorded_edits: BTreeSet<_> = evidence
        .iter()
        .filter(|row| {
            matches!(
                row.kind,
                ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
            )
        })
        .filter_map(|row| operation_occurrence(row, "succeeded"))
        .collect();
    let mut timeline = Vec::new();
    let mut chronology = turn_review::CheckChronology::default();
    for row in evidence {
        let label = match &row.kind {
            ObservationKind::PullRequestRaised { .. } => Some("Work result"),
            ObservationKind::FileEdit(_) | ObservationKind::FileChange(_) => {
                chronology.change(row.observed_at_unix_ns);
                None
            }
            ObservationKind::Check { .. } => {
                chronology.check(row.observed_at_unix_ns);
                None
            }
            ObservationKind::Diagnostic { severity, .. } if severity == "error" => Some("Error"),
            ObservationKind::Lifecycle { state, .. } if state == "failed" => Some("Error"),
            ObservationKind::Tool { category, result }
                if category == "file"
                    && operation_occurrence(row, result)
                        .is_some_and(|operation| recorded_edits.contains(&operation)) =>
            {
                continue;
            }
            ObservationKind::Tool { .. } => None,
            _ => continue,
        };
        let (kind, mut value) = turn_review::describe_review_observation(row);
        if matches!(row.kind, ObservationKind::PullRequestRaised { .. }) {
            let outcome = turn_identity(row)
                .and_then(|turn| turn_endings.get(&turn))
                .map_or("turn end unrecorded on page".into(), |(state, reason)| {
                    lifecycle(state, *reason)
                });
            value.push_str(" · ");
            value.push_str(&outcome);
        }
        let time = agenturm_ui::work_log::clock_label(row.observed_at_unix_ns);
        timeline.push(metric(label.unwrap_or(kind), format!("{value} · {time}")));
    }
    let mut rows = Vec::new();
    if let Some(note) = chronology.note(coverage) {
        rows.push(metric("Check timing", note));
    }
    if let Some(note) = coverage.note() {
        rows.push(metric("Coverage", note));
    }
    rows.extend(rows_or_empty(
        timeline,
        "No checks, tools, errors, or work results on this page",
    ));
    rows
}

fn mcp_rows(evidence: &[&Observation], scope: ViewScope) -> (Vec<MetricRow>, Vec<OperationRow>) {
    let detailed: BTreeSet<_> = evidence
        .iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::McpCall { result, .. } => operation_occurrence(row, result),
            _ => None,
        })
        .collect();
    evidence
        .iter()
        .filter(|row| match &row.kind {
            ObservationKind::McpCall { .. } => true,
            ObservationKind::Tool { category, result } if category == "mcp" => {
                operation_occurrence(row, result)
                    .is_none_or(|occurrence| !detailed.contains(&occurrence))
            }
            _ => false,
        })
        .map(|row| {
            let identity = row
                .identity
                .session_id
                .as_ref()
                .zip(row.identity.operation_id.as_ref())
                .map(|(session_id, operation_id)| OperationIdentity {
                    source_id: row.harness_id.as_str().to_owned(),
                    session_id: session_id.clone(),
                    worker_id: row.identity.worker_id.clone(),
                    turn_id: row.identity.turn_id.clone(),
                    operation_id: operation_id.clone(),
                });
            (
                activity_row(row, scope),
                operation_summary(row, &[row], identity),
            )
        })
        .unzip()
}

type OperationOccurrence<'a> = (
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    u64,
    &'a str,
);

fn operation_occurrence<'a>(
    row: &'a Observation,
    result: &'a str,
) -> Option<OperationOccurrence<'a>> {
    Some((
        row.harness_id.as_str(),
        row.identity.session_id.as_deref(),
        row.identity.worker_id.as_deref(),
        row.identity.turn_id.as_deref(),
        row.identity.operation_id.as_deref()?,
        row.observed_at_unix_ns,
        result,
    ))
}

fn usage_rows(evidence: &[&Observation], scope: ViewScope) -> Vec<MetricRow> {
    rows_or_empty(
        evidence
            .iter()
            .filter(|row| {
                matches!(
                    row.kind,
                    ObservationKind::Usage { .. }
                        | ObservationKind::CreditUsage { .. }
                        | ObservationKind::ReportedCost(_)
                        | ObservationKind::SpanTokenUsage(_)
                )
            })
            .map(|row| activity_row(row, scope))
            .collect(),
        "No reported usage on this page",
    )
}

type ProgressScope<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);

#[derive(Default)]
struct TraceEvidence<'a> {
    spans: Vec<(&'a Observation, &'a TraceSpan)>,
    usage: Vec<(&'a Observation, &'a SpanTokenUsage)>,
    progress: BTreeMap<ProgressScope<'a>, (&'a Observation, &'a TraceProgress)>,
}

fn trace_presentation(
    evidence: &[&Observation],
    scope: ViewScope,
    owner: Option<&TraceOwnerContext>,
) -> (Vec<MetricRow>, EvidenceTable) {
    trace_presentation_with_providers(evidence, scope, owner, &BTreeMap::new())
}

fn trace_presentation_with_providers(
    evidence: &[&Observation],
    scope: ViewScope,
    owner: Option<&TraceOwnerContext>,
    providers: &BTreeMap<String, String>,
) -> (Vec<MetricRow>, EvidenceTable) {
    let mut traces = BTreeMap::<_, TraceEvidence<'_>>::new();
    for &row in evidence {
        let Some(session) = row.identity.session_id.as_deref() else {
            continue;
        };
        let source = row.harness_id.as_str();
        match &row.kind {
            ObservationKind::TraceSpan(span) => traces
                .entry((source, session, span.trace_id.as_str()))
                .or_default()
                .spans
                .push((row, span)),
            ObservationKind::SpanTokenUsage(usage) => traces
                .entry((source, session, usage.span.trace_id.as_str()))
                .or_default()
                .usage
                .push((row, usage)),
            ObservationKind::TraceProgress(progress) => {
                let owner = (
                    progress.target_source_id.as_deref(),
                    row.identity.turn_id.as_deref(),
                    row.identity.worker_id.as_deref(),
                );
                let recent = traces
                    .entry((source, session, progress.trace_id.as_str()))
                    .or_default()
                    .progress
                    .entry(owner)
                    .or_insert((row, progress));
                if observation_order(row) > observation_order(recent.0) {
                    *recent = (row, progress);
                }
            }
            _ => {}
        }
    }
    let mut groups: Vec<_> = traces
        .into_iter()
        .filter(|(_, evidence)| !evidence.spans.is_empty() || !evidence.progress.is_empty())
        .collect();
    for (_, evidence) in &mut groups {
        evidence
            .spans
            .sort_unstable_by_key(|&(row, span)| (span.started_at_unix_ns, observation_order(row)));
    }
    // Error traces first, then slowest wall-clock duration, then the stable
    // BTreeMap identity order (never an ID as a display label).
    groups.sort_by(|(_, left), (_, right)| {
        let left_error = left
            .spans
            .iter()
            .any(|(_, span)| span.status == agenturm_kernel::TraceStatus::Error);
        let right_error = right
            .spans
            .iter()
            .any(|(_, span)| span.status == agenturm_kernel::TraceStatus::Error);
        let left_duration = table::trace_wall_duration_ns(&left.spans).unwrap_or(0);
        let right_duration = table::trace_wall_duration_ns(&right.spans).unwrap_or(0);
        right_error
            .cmp(&left_error)
            .then_with(|| right_duration.cmp(&left_duration))
    });

    let mut rows = Vec::new();
    let mut trace_rows = Vec::with_capacity(groups.len());
    let mut trace_targets = Vec::with_capacity(groups.len());
    let mut trace_references = Vec::with_capacity(groups.len());
    for (index, ((source, session, _trace), evidence)) in groups.into_iter().enumerate() {
        let runtime = owner
            .and_then(|owner| owner.runtime.clone())
            .filter(|runtime| !runtime.trim().is_empty())
            .unwrap_or_else(|| {
                providers
                    .get(source)
                    .cloned()
                    .unwrap_or_else(|| provider_label(source, None))
            });
        if !evidence.spans.is_empty() {
            let (trace_row, operation_targets, references) =
                table::trace(source, session, _trace, &evidence, owner, &runtime);
            trace_rows.push(trace_row);
            trace_targets.push(operation_targets);
            trace_references.push(references);
        }
        let label = match scope {
            ViewScope::Workspace | ViewScope::Session => {
                format!("Trace {} · {runtime}", index + 1)
            }
        };
        rows.push(metric("Trace", label));
        for (row, progress) in evidence.progress.into_values() {
            let value = with_time(row, progress_description(progress));
            rows.push(metric("Latest progress", value));
        }
        for (row, span) in evidence.spans {
            let duration = row
                .observed_at_unix_ns
                .saturating_sub(span.started_at_unix_ns);
            rows.push(metric(
                "Span",
                format!(
                    "Started {} · {} · {}",
                    timestamp_at(span.started_at_unix_ns),
                    span.status.as_str(),
                    duration_millis(duration),
                ),
            ));
        }
    }
    let mut table = table::TRACES.table(trace_rows);
    table.operation_targets = trace_targets;
    table.references = trace_references;
    (rows, table)
}

fn progress_description(progress: &TraceProgress) -> String {
    let mut value = progress.stage.clone();
    match progress.percent_basis_points {
        Some(points) if points % 100 == 0 => value.push_str(&format!(" · {}%", points / 100)),
        Some(points) => value.push_str(&format!(" · {}.{:02}%", points / 100, points % 100)),
        None => value.push_str(" · percent unavailable"),
    }
    value
}

fn operation_rows(evidence: &[&Observation]) -> (Vec<MetricRow>, Vec<OperationRow>) {
    let mut operations: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for row in evidence {
        if let (Some(session), Some(operation)) = (
            row.identity.session_id.as_deref(),
            row.identity.operation_id.as_deref(),
        ) {
            let key = (
                row.harness_id.as_str(),
                session,
                row.identity.worker_id.as_deref(),
                operation,
            );
            operations.entry(key).or_default().push(*row);
        }
    }

    let mut groups = Vec::new();
    for ((source, session, worker, operation), rows) in operations {
        let turns: BTreeSet<_> = rows
            .iter()
            .filter_map(|row| row.identity.turn_id.as_deref())
            .collect();
        if turns.len() <= 1 {
            groups.push((source, session, worker, operation, rows));
        } else {
            // An operation ID reused across turns cannot bind records with
            // missing turn identities to either reported turn.
            let mut by_turn: BTreeMap<_, Vec<_>> = BTreeMap::new();
            for row in rows {
                by_turn
                    .entry(row.identity.turn_id.as_deref())
                    .or_default()
                    .push(row);
            }
            groups.extend(
                by_turn
                    .into_values()
                    .map(|rows| (source, session, worker, operation, rows)),
            );
        }
    }
    groups.sort_unstable_by_key(|(_, _, _, _, rows)| observation_order(rows[0]));

    let summaries = groups
        .iter()
        .map(|(source, session, worker, operation, rows)| {
            let latest = rows.last().expect("operation group has observations");
            operation_summary(
                latest,
                rows,
                Some(OperationIdentity {
                    source_id: (*source).to_owned(),
                    session_id: (*session).to_owned(),
                    worker_id: worker.map(str::to_owned),
                    turn_id: rows
                        .iter()
                        .find_map(|observation| observation.identity.turn_id.clone()),
                    operation_id: (*operation).to_owned(),
                }),
            )
        })
        .collect();
    let metrics = groups
        .into_iter()
        .flat_map(|(_, _, _, _, rows)| {
            rows.into_iter().map(|row| {
                let (label, value) = describe_observation(row);
                metric(label, with_time(row, value))
            })
        })
        .collect();
    (metrics, summaries)
}

fn operation_summary(
    row: &Observation,
    group: &[&Observation],
    identity: Option<OperationIdentity>,
) -> OperationRow {
    let mut result = None;
    let mut name = None;
    let mut server = None;
    let mut duration = None;
    let mut activity = Vec::new();
    let mut details = vec![metric("Source", row.harness_id.as_str())];
    for (label, value) in [
        ("Session", &row.identity.session_id),
        ("Worker", &row.identity.worker_id),
        ("Operation ID", &row.identity.operation_id),
    ] {
        if let Some(value) = value {
            details.push(metric(label, value));
        }
    }
    for turn in group
        .iter()
        .filter_map(|r| r.identity.turn_id.as_deref())
        .collect::<BTreeSet<_>>()
    {
        details.push(metric("Turn", turn));
    }
    let mut mcp_event = None;
    if duration.is_none() && group.len() >= 2 {
        let earliest = group
            .iter()
            .map(|observation| observation.observed_at_unix_ns)
            .min()
            .unwrap_or(0);
        let latest = group
            .iter()
            .map(|observation| observation.observed_at_unix_ns)
            .max()
            .unwrap_or(0);
        if latest > earliest {
            duration = Some(duration_millis(latest.saturating_sub(earliest)));
        }
    }
    for observation in group {
        match &observation.kind {
            ObservationKind::McpCall {
                server: host,
                tool,
                method,
                duration_ns,
                result: state,
            } => {
                mcp_event = Some((
                    observation.harness_id.as_str().to_owned(),
                    observation.event_id.clone(),
                    observation.revision,
                ));
                name = Some(tool.as_deref().unwrap_or(method.as_str()));
                server = host.as_deref();
                duration = duration_ns.map(duration_millis);
                result = Some(state.as_str());
            }
            ObservationKind::Tool {
                category,
                result: state,
            } => {
                name.get_or_insert(match category.as_str() {
                    "file" => "File operation",
                    "shell" => "Shell command",
                    "mcp" => "MCP call",
                    _ => "Tool call",
                });
                result = Some(state.as_str());
            }
            _ => {}
        }
        let (label, description) = describe_observation(observation);
        let entry = metric(label, with_time(observation, description));
        let primary = std::ptr::eq(*observation, row);
        if matches!(&observation.kind, ObservationKind::McpCall { .. }) {
            // Typed MCP method/server/result detail belongs with references.
            details.push(entry);
        } else if matches!(
            &observation.kind,
            ObservationKind::Tool { .. }
                | ObservationKind::FileChange(_)
                | ObservationKind::FileEdit(_)
                | ObservationKind::Check { .. }
        ) {
            if !(primary && matches!(&observation.kind, ObservationKind::Tool { .. })) {
                activity.push(entry);
            }
        } else {
            details.push(entry);
        }
        if let ObservationKind::FileChange(change) = &observation.kind {
            details.push(metric("Digest", &change.digest));
        }
    }
    OperationRow {
        time: timestamp(row),
        tool: name.unwrap_or_else(|| describe_observation(row).0).into(),
        server: server.map(str::to_owned),
        result: result.map(str::to_owned),
        latency: duration,
        activity,
        evidence: details,
        mcp_event,
        identity,
    }
}

fn activity_row(row: &Observation, scope: ViewScope) -> MetricRow {
    let (label, mut value) = describe_observation(row);
    if matches!(&row.kind, ObservationKind::ReportedCost(cost) if cost.native_origin.is_some()) {
        value.push_str(&format!(" · revision {}", row.revision));
    }
    let _ = scope;
    let value = with_time(row, value);
    metric(label, value)
}

fn metric(label: &str, value: impl Into<String>) -> MetricRow {
    MetricRow {
        label: label.into(),
        value: value.into(),
    }
}

fn rows_or_empty(rows: Vec<MetricRow>, empty: &str) -> Vec<MetricRow> {
    if rows.is_empty() {
        return vec![metric("Evidence", empty)];
    }
    rows
}

/// Generic pane rows for the work log, used when the pane renders outside
/// its evidence table. Exact ids stay out of ordinary rows.
pub(super) fn work_log_rows(page: &agenturm_ui::WorkLogPage, exact_agent: bool) -> Vec<MetricRow> {
    if page.entries.is_empty() {
        return vec![metric(
            "Evidence",
            if exact_agent {
                "No recorded work for this session on this page"
            } else {
                "No recorded work on this page"
            },
        )];
    }
    page.entries
        .iter()
        .map(|entry| {
            metric(
                &entry.label,
                format!(
                    "{} · {} · {}",
                    agenturm_ui::work_log::clock_label(entry.observed_at_unix_ns),
                    entry.actor.label(),
                    entry.result.label()
                ),
            )
        })
        .collect()
}

fn with_time(row: &Observation, description: String) -> String {
    format!("{} · {description}", timestamp(row))
}

fn timestamp(row: &Observation) -> String {
    let nanos = row.observed_at_unix_ns;
    if nanos == 0 && matches!(row.kind, ObservationKind::Diagnostic { .. }) {
        return "Time unavailable".into();
    }
    timestamp_at(nanos)
}

fn timestamp_at(nanos: u64) -> String {
    agenturm_ui::time_format::timestamp(nanos)
}

fn duration_millis(duration: u64) -> String {
    let ms = duration / 1_000_000;
    let nanos = duration % 1_000_000;
    if nanos == 0 {
        return format!("{ms} ms");
    }
    let fraction = format!("{nanos:06}");
    format!("{ms}.{} ms", fraction.trim_end_matches('0'))
}

fn lifecycle(state: &str, reason: Option<&str>) -> String {
    if state == "failed"
        && let Some(failure) =
            reason.and_then(agenturm_kernel::provider_failure::ProviderHttpFailure::from_reason)
    {
        return match failure.reported_delay() {
            Some(delay) => format!("{failure} · {delay}"),
            None => failure.to_string(),
        };
    }
    reason.map_or_else(|| state.to_owned(), |reason| format!("{state} · {reason}"))
}

pub(super) fn describe_observation(row: &Observation) -> (&'static str, String) {
    match &row.kind {
        ObservationKind::SessionStarted => ("Session", "started".into()),
        ObservationKind::SessionEnded => ("Session", "ended".into()),
        ObservationKind::HostSample(sample) => (
            "Host sample",
            format!("{} recorded processes", sample.processes.len()),
        ),
        ObservationKind::Activity { category } => ("Activity", category.clone()),
        ObservationKind::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            total_tokens,
        } => {
            let counters = [
                ("input", input_tokens),
                ("output", output_tokens),
                ("cache read", cache_read_tokens),
                ("cache write", cache_write_tokens),
                ("total", total_tokens),
            ];
            let value = counters
                .into_iter()
                .filter_map(|(name, count)| count.map(|count| format!("{name} {count}")))
                .collect::<Vec<_>>()
                .join(" · ");
            ("Usage", value)
        }
        ObservationKind::CreditUsage { nanocredits } => (
            "Credit usage",
            format!("{} credits", format_credits(*nanocredits)),
        ),
        ObservationKind::ReportedCost(cost) => {
            let mut value = format_reported_cost(cost);
            if let Some(origin) = cost.native_origin {
                if origin.rounded {
                    value.insert_str(0, "Approx. ");
                }
                let label = match origin.basis {
                    agenturm_kernel::NativeCostBasis::Estimate => "Cost estimate",
                    agenturm_kernel::NativeCostBasis::ProviderReported => "Provider-reported cost",
                    agenturm_kernel::NativeCostBasis::Unknown => {
                        value.push_str(" · billing basis unknown");
                        "Reported cost"
                    }
                };
                return (label, value);
            }
            if let Some(span) = &cost.span {
                value.push_str(&format!(" · span {}", span.span_id));
            }
            ("Reported cost", value)
        }
        ObservationKind::SpanTokenUsage(usage) => {
            let counters = [
                ("input", usage.input_tokens),
                ("output", usage.output_tokens),
                ("cache read input", usage.cache_read_input_tokens),
                ("cache write input", usage.cache_write_input_tokens),
                ("reasoning output", usage.reasoning_output_tokens),
                ("total", usage.total_tokens),
            ];
            let mut fields: Vec<_> = counters
                .into_iter()
                .filter_map(|(label, value)| value.map(|value| format!("{label} {value}")))
                .collect();
            fields.push(format!("span {}", usage.span.span_id));
            ("Span token usage", fields.join(" · "))
        }
        ObservationKind::Tool { category, result } => ("Tool", format!("{category} · {result}")),
        ObservationKind::FileEdit(edit) => {
            let summary = [
                (edit.added, "added"),
                (edit.updated, "updated"),
                (edit.deleted, "deleted"),
                (edit.moved, "moved"),
            ]
            .into_iter()
            .filter(|(count, _)| *count != 0)
            .map(|(count, action)| format!("{count} {action}"))
            .collect::<Vec<_>>()
            .join(" · ");
            ("File edit", summary)
        }
        ObservationKind::FileChange(change) => ("File change", format!("{} files", change.files)),
        ObservationKind::McpCall {
            server,
            tool,
            method,
            duration_ns,
            result,
        } => {
            let mut fields = vec![method.as_str().to_owned(), result.clone()];
            if let Some(server) = server {
                fields.push(format!("server {server}"));
            }
            if let Some(tool) = tool {
                fields.push(format!("tool {tool}"));
            }
            if let Some(duration) = duration_ns {
                fields.push(duration_millis(*duration));
            }
            ("MCP call", fields.join(" · "))
        }
        ObservationKind::TraceProgress(progress) => ("Progress", progress_description(progress)),
        ObservationKind::InternalReview(review) => {
            ("Internal review", review.state.as_str().into())
        }
        ObservationKind::NativeRequest(request) => (
            "Native request",
            format!(
                "{} · {}",
                request.request_kind.as_str(),
                request.state.as_str()
            ),
        ),
        ObservationKind::PermissionDecision(decision) => (
            "Permission decision",
            permissions::presentation(row, decision).activity_value(),
        ),
        ObservationKind::TraceSpanSummary(summary) => (
            "Span classification",
            format!(
                "Agent run {} · reported error {}",
                summary.agent_run, summary.reported_error
            ),
        ),
        ObservationKind::OtlpActivityLog(log) => (
            "Activity log",
            if log.reported_error {
                "Reported error".into()
            } else {
                "Recorded activity".into()
            },
        ),
        ObservationKind::OtlpErrorLog(log) => (
            "Error log",
            format!("Reported severity {}", log.severity_number),
        ),
        ObservationKind::MetricDescriptor(_) => (
            "Metric description",
            "Reported instrument description".into(),
        ),
        ObservationKind::MetricPoint(point) => (
            "Metric point",
            format!(
                "{} · {} · {}",
                point.series.name,
                point.series.kind.label(),
                point.series.unit
            ),
        ),
        ObservationKind::TraceSpan(span) => ("Trace span", span.status.as_str().into()),
        ObservationKind::Lifecycle { state, reason_code } => {
            ("Lifecycle", lifecycle(state, reason_code.as_deref()))
        }
        ObservationKind::Check { category, result } => ("Check", format!("{category} · {result}")),
        ObservationKind::PullRequestRaised { repository, number } => (
            "Pull request raised",
            format!("https://github.com/{repository}/pull/{number}"),
        ),
        ObservationKind::Relationship {
            relationship_kind, ..
        } => ("Session relationship", relationship_kind.as_str().into()),
        ObservationKind::WorkerSpawn(_) => ("Worker declared", "Child worker".into()),
        ObservationKind::WorkerLaunch(_) => ("Worker launched", "Child worker".into()),
        ObservationKind::Message { role } => ("Message role", role.clone()),
        ObservationKind::Diagnostic { code, severity } => {
            ("Diagnostic", format!("{code} · {severity}"))
        }
        ObservationKind::ArtifactRevision(artifact) => {
            ("Artifact revision", artifact.artifact_kind.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{McpMethod, ObservationIdentity};
    use turn_review::Coverage;

    #[test]
    fn mcp_view_prefers_exact_details_and_retains_other_call_evidence() {
        let coarse = tool(1, "mcp", "failed", Some("turn-1"));
        let mut detailed = coarse.clone();
        detailed.event_id = "mcp-details".into();
        detailed.kind = ObservationKind::McpCall {
            server: Some("github".into()),
            tool: Some("search_code".into()),
            method: McpMethod::ToolsCall,
            duration_ns: Some(1_000_000_005),
            result: "failed".into(),
        };
        let mut other_source = coarse.clone();
        other_source.harness_id = ExtensionId::parse("harness.pi").unwrap();
        let (rows, calls) = mcp_rows(
            &[
                &coarse,
                &other_source,
                &detailed,
                &tool(2, "mcp", "started", None),
            ],
            ViewScope::Workspace,
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(calls[1].tool, "search_code");
        assert_eq!(calls[1].server.as_deref(), Some("github"));
        assert_eq!(rows[0].label, "Tool");
        assert_eq!(rows[1].label, "MCP call");
        assert!(rows[1].value.contains("tools/call · failed"));
        assert!(
            rows[1]
                .value
                .contains("server github · tool search_code · 1000.000005 ms")
        );
        assert!(rows[2].value.contains("mcp · started"));
    }

    fn observation(sequence: u64, kind: ObservationKind, turn: Option<&str>) -> Observation {
        let mut identity = ObservationIdentity::session("session-a");
        identity.turn_id = turn.map(str::to_owned);
        Observation {
            harness_id: ExtensionId::parse("harness.codex").unwrap(),
            event_id: format!("event-{sequence}"),
            revision: 0,
            identity,
            observed_at_unix_ns: sequence * 1_000_000_000,
            kind,
        }
    }

    #[test]
    fn trace_pane_shows_latest_reported_progress_per_worker_without_a_span() {
        let progress = |sequence, worker: &str, stage: &str, percent_basis_points| {
            let mut row = observation(
                sequence,
                ObservationKind::TraceProgress(TraceProgress {
                    trace_id: "11".repeat(16),
                    target_source_id: Some("harness.codex".into()),
                    stage: stage.into(),
                    percent_basis_points,
                }),
                Some("turn-1"),
            );
            row.harness_id = ExtensionId::parse("otlp.fixture").unwrap();
            row.identity.worker_id = Some(worker.into());
            row
        };
        let old = progress(1, "worker-one", "first-stage", Some(0));
        let latest = progress(3, "worker-one", "new-stage", None);
        let sibling = progress(2, "worker-two", "sibling-stage", Some(0));
        let (rows, table) =
            trace_presentation(&[&latest, &old, &sibling], ViewScope::Workspace, None);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].label, "Trace");
        assert_eq!(rows[1].label, "Latest progress");
        assert!(rows[1].value.contains("new-stage · percent unavailable"));
        assert!(!rows[1].value.contains(" · Worker"));
        assert!(!rows[1].value.contains("worker-one"));
        assert!(rows[2].value.contains("sibling-stage · 0%"));
        assert!(!rows[2].value.contains(" · Worker"));
        assert!(!rows[2].value.contains("worker-two"));
        for value in rows.iter().map(|row| row.value.as_str()) {
            assert!(!value.contains("harness.codex"), "{value}");
            assert!(!value.contains("otlp.fixture"), "{value}");
        }
        // With no spans there is no execution tree inspector to attach.
        assert!(table.rows.is_empty());
        let activity = activity_row(&old, ViewScope::Session);
        assert!(activity.value.contains("first-stage · 0%"));
        assert!(!activity.value.contains("harness.codex"));
    }

    #[test]
    fn trace_table_reports_only_an_exact_root_spans_recorded_tokens() {
        use agenturm_kernel::{TraceSpanIdentity, TraceStatus};
        let trace_id = "11".repeat(16);
        let span_id = "22".repeat(8);
        let root = observation(
            1,
            ObservationKind::TraceSpan(TraceSpan {
                trace_id: trace_id.clone(),
                span_id: span_id.clone(),
                parent_span_id: None,
                target_source_id: None,
                target_operation_id: None,
                started_at_unix_ns: 1,
                status: TraceStatus::Ok,
            }),
            Some("root-turn"),
        );
        let usage = |sequence, turn, input| {
            observation(
                sequence,
                ObservationKind::SpanTokenUsage(SpanTokenUsage {
                    span: TraceSpanIdentity {
                        trace_id: trace_id.clone(),
                        span_id: span_id.clone(),
                    },
                    target_source_id: None,
                    input_tokens: Some(input),
                    output_tokens: None,
                    cache_read_input_tokens: None,
                    cache_write_input_tokens: None,
                    reasoning_output_tokens: None,
                    total_tokens: None,
                }),
                turn,
            )
        };
        let different_turn = usage(2, Some("sibling-turn"), 99);
        let matching = usage(3, Some("root-turn"), 0);
        let mut different_source = matching.clone();
        different_source.harness_id = ExtensionId::parse("otlp.sibling").unwrap();
        let (_, table) = trace_presentation(
            &[&root, &matching, &different_turn, &different_source],
            ViewScope::Workspace,
            None,
        );
        assert_eq!(table.rows.len(), 1);
        assert_eq!(
            table.rows[0].cells,
            ["ok", "00:00:00Z", "999.999999 ms", "1"]
        );
        let started = format!("Started {}", timestamp_at(1));
        assert!(
            table.rows[0]
                .details
                .iter()
                .any(|detail| { detail.label == "Owner" && detail.value == "Codex session" })
        );
        assert!(table.rows[0].details.iter().any(|detail| {
            detail.label == "Span"
                && detail.value.starts_with(&started)
                && detail.value.contains("ok")
        }));
        assert!(
            !table.rows[0].details.iter().any(|detail| {
                detail.value.contains(&span_id) || detail.value.contains(&trace_id)
            })
        );
        assert!(
            table.references[0]
                .iter()
                .any(|detail| { detail.label == "Span" && detail.value.contains(&span_id) })
        );
        assert!(
            table.references[0]
                .iter()
                .any(|detail| { detail.label == "Trace" && detail.value == trace_id })
        );
        let tokens_of = |table: &EvidenceTable| {
            table.rows[0]
                .details
                .iter()
                .find(|detail| detail.label == "Root tokens in / out")
                .map(|detail| detail.value.clone())
                .unwrap()
        };
        let (_, table) = trace_presentation(&[&root, &different_turn], ViewScope::Workspace, None);
        assert_eq!(tokens_of(&table), "Unavailable");
        let duplicate = usage(4, Some("root-turn"), 9999);
        let (_, table) =
            trace_presentation(&[&root, &matching, &duplicate], ViewScope::Workspace, None);
        assert_eq!(tokens_of(&table), "Unavailable");
    }

    #[test]
    fn session_trace_pane_leads_with_owner_and_keeps_exact_ids_in_references() {
        use agenturm_kernel::TraceStatus;
        let trace_id = "aa".repeat(16);
        let span_id = "bb".repeat(8);
        let mut session = recorded_session("harness.pi.fixture", "session-uuid");
        session.task_title = Some("Checkout review".into());
        session.provider_display_name = Some("Pi".into());
        let mut span = observation(
            2,
            ObservationKind::TraceSpan(TraceSpan {
                trace_id: trace_id.clone(),
                span_id: span_id.clone(),
                parent_span_id: None,
                target_source_id: Some("harness.pi.fixture".into()),
                target_operation_id: Some("operation-uuid".into()),
                started_at_unix_ns: 1,
                status: TraceStatus::Ok,
            }),
            Some("turn-uuid"),
        );
        span.harness_id = ExtensionId::parse("otlp.fixture").unwrap();
        span.identity.session_id = Some("session-uuid".into());
        span.identity.worker_id = Some("worker-uuid".into());
        let mut snapshot = Snapshot {
            observations: vec![span],
            history_snapshot_id: 4.into(),
            ..Default::default()
        };
        let (pane, table) = add_session_trace_pane_for_session(&mut snapshot, &session);
        let context = |label: &str| {
            table
                .context
                .iter()
                .find(|row| row.label == label)
                .unwrap_or_else(|| panic!("missing context {label}"))
        };
        assert_eq!(
            table
                .context
                .iter()
                .filter(|row| row.value == "Checkout review")
                .count(),
            1
        );
        assert_eq!(context("Owner").value, "Checkout review");
        assert_eq!(context("Runtime").value, "Pi");
        assert_eq!(
            context("Scope").value,
            "Explicit links to the selected session"
        );
        for row in &table.context {
            for raw in [
                "session-uuid",
                "harness.pi.fixture",
                "otlp.fixture",
                &trace_id,
                &span_id,
            ] {
                assert!(!row.value.contains(raw), "context leaked {raw}: {row:?}");
            }
        }
        let pane_rows = &snapshot.panes[&pane].rows;
        assert!(
            pane_rows
                .iter()
                .any(|row| row.label == "Owner" && row.value == "Checkout review")
        );
        assert!(
            pane_rows
                .iter()
                .any(|row| row.label == "Runtime" && row.value == "Pi")
        );
        assert!(!pane_rows.iter().any(|row| {
            [
                "session-uuid",
                "harness.pi.fixture",
                "otlp.fixture",
                &trace_id,
                &span_id,
            ]
            .iter()
            .any(|raw| row.value.contains(raw))
        }));
        let details = &table.rows[0].details;
        assert!(
            details
                .iter()
                .any(|row| row.label == "Owner" && row.value == "Checkout review")
        );
        assert!(
            details
                .iter()
                .any(|row| row.label == "Runtime" && row.value == "Pi")
        );
        assert!(
            details
                .iter()
                .any(|row| row.label == "Task" && row.value == "Checkout review")
        );
        for raw in [
            "session-uuid",
            "harness.pi.fixture",
            "otlp.fixture",
            &trace_id,
            &span_id,
            "turn-uuid",
            "worker-uuid",
            "operation-uuid",
        ] {
            assert!(
                !details.iter().any(|row| row.value.contains(raw)),
                "ordinary detail leaked {raw}: {details:?}"
            );
        }
        let references = &table.references[0];
        for (label, expected) in [
            ("Trace", trace_id.as_str()),
            ("Source", "otlp.fixture"),
            ("Session", "session-uuid"),
            ("Turn", "turn-uuid"),
            ("Worker", "worker-uuid"),
        ] {
            assert!(
                references
                    .iter()
                    .any(|row| row.label == label && row.value == expected),
                "missing {label} reference: {references:?}"
            );
        }
        assert!(
            references
                .iter()
                .any(|row| row.label == "Span" && row.value.contains(&span_id))
        );
        assert!(
            references
                .iter()
                .any(|row| row.label == "Span" && row.value.contains("operation-uuid"))
        );
    }

    #[test]
    fn trace_owner_context_preserves_configured_names_and_otlp_without_catalog() {
        let otlp = recorded_session("otlp.fixture", "session-a");
        let context = TraceOwnerContext::for_session(&otlp);
        assert_eq!(context.owner.as_deref(), Some("OTLP session"));
        assert_eq!(context.runtime.as_deref(), Some("OTLP"));
        let mut configured = recorded_session("harness.reader", "session-b");
        configured.provider_display_name = Some("Independent Reader".into());
        let context = TraceOwnerContext::for_session(&configured);
        assert_eq!(context.owner.as_deref(), Some("Independent Reader session"));
        assert_eq!(context.runtime.as_deref(), Some("Independent Reader"));
    }

    #[test]
    fn workspace_provider_labels_feed_trace_owner_and_runtime_labels() {
        use agenturm_kernel::TraceStatus;
        let span = |sequence: u64, source: &str, trace_id: &str, span_id: &str| {
            let mut row = observation(
                sequence,
                ObservationKind::TraceSpan(TraceSpan {
                    trace_id: trace_id.into(),
                    span_id: span_id.into(),
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: sequence,
                    status: TraceStatus::Ok,
                }),
                Some("turn-a"),
            );
            row.harness_id = ExtensionId::parse(source).unwrap();
            row
        };
        let mut snapshot = Snapshot {
            observations: vec![
                span(1, "harness.reader", &"11".repeat(16), &"aa".repeat(8)),
                span(2, "otlp.fixture", &"22".repeat(16), &"bb".repeat(8)),
            ],
            ..Default::default()
        };
        let authority = crate::discovery::SourceAuthority {
            follow: None,
            sources: vec![crate::discovery::AuthorizedSource {
                source_id: "harness.reader".into(),
                plugin_id: "reader.plugin".into(),
                source_root: std::path::PathBuf::from("/tmp/reader"),
            }],
            codex_home: None,
            provider_display_names: BTreeMap::from([(
                "reader.plugin".to_owned(),
                Box::<str>::from("Independent Reader"),
            )]),
            roster_formats: BTreeMap::new(),
        };
        let providers = workspace_provider_labels(&snapshot, Some(&authority));
        assert_eq!(
            providers.get("harness.reader").map(String::as_str),
            Some("Independent Reader")
        );
        assert_eq!(
            providers.get("otlp.fixture").map(String::as_str),
            Some("OTLP")
        );
        let mut panes = add_workspace_panes_with_providers(&mut snapshot, &providers);
        let table = panes.evidence.remove(&panes.traces).unwrap();
        assert_eq!(table.rows.len(), 2);
        for (row, references) in table.rows.iter().zip(&table.references) {
            let source = references
                .iter()
                .find(|entry| entry.label == "Source")
                .unwrap()
                .value
                .as_str();
            let expected = match source {
                "harness.reader" => "Independent Reader",
                "otlp.fixture" => "OTLP",
                other => panic!("unexpected source {other}"),
            };
            assert!(
                row.details
                    .iter()
                    .any(|entry| { entry.label == "Runtime" && entry.value == expected }),
                "{source}: {:?}",
                row.details
            );
            assert!(
                row.details.iter().any(|entry| {
                    entry.label == "Owner" && entry.value == format!("{expected} session")
                }),
                "{source}: {:?}",
                row.details
            );
            assert!(!row.details.iter().any(|entry| {
                entry.value.contains("harness.reader") || entry.value.contains("otlp.fixture")
            }));
        }
    }

    #[test]
    fn turn_review_observed_time_uses_only_the_exact_turn_and_worker() {
        let turn = agenturm_ui::RecordedTurn {
            harness_id: "harness.codex".into(),
            session_id: "session-a".into(),
            turn_id: "turn-1".into(),
            worker_id: Some("worker-a".into()),
            snapshot_id: Default::default(),
            observed_at_unix_ns: 0,
            lifecycle: None,
        };
        let mut exact = observation(
            1,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
            Some("turn-1"),
        );
        exact.identity.worker_id = Some("worker-a".into());
        let future = Observation {
            harness_id: ExtensionId::parse("harness.codex").unwrap(),
            event_id: "future".into(),
            revision: 0,
            identity: ObservationIdentity {
                worker_id: Some("worker-b".into()),
                ..ObservationIdentity::session("session-a")
            },
            observed_at_unix_ns: 99_000_000_000,
            kind: ObservationKind::SessionStarted,
        };
        let other_turn = Observation {
            identity: ObservationIdentity {
                turn_id: Some("turn-2".into()),
                worker_id: Some("worker-a".into()),
                ..ObservationIdentity::session("session-a")
            },
            event_id: "other-turn".into(),
            observed_at_unix_ns: 50_000_000_000,
            ..future.clone()
        };
        let snapshot = Snapshot {
            observations: vec![exact, future, other_turn],
            ..Default::default()
        };
        let (rows, _, _) =
            turn_review_rows(&snapshot, &turn, None, turn_review::Coverage::Complete);
        assert_eq!(
            rows.iter()
                .find(|row| row.label == "Turn observed")
                .unwrap()
                .value,
            timestamp_at(1_000_000_000)
        );
    }
    fn tool(sequence: u64, category: &str, result: &str, turn: Option<&str>) -> Observation {
        let mut row = observation(
            sequence,
            ObservationKind::Tool {
                category: category.into(),
                result: result.into(),
            },
            turn,
        );
        row.identity.operation_id = Some("call-1".into());
        row
    }

    fn pane<'a>(snapshot: &'a Snapshot, name: &str) -> &'a PaneModel {
        &snapshot.panes[&ExtensionId::parse(format!("app.session-{name}")).unwrap()]
    }

    fn recorded_session(source: &str, id: &str) -> RecordedSession {
        RecordedSession {
            harness_id: source.into(),
            session_id: id.into(),
            provider_display_name: None,
            worker_id: None,
            task_title: None,
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 0,
            snapshot_id: Default::default(),
            state: None,
            reason: None,
            turn_id: None,
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: agenturm_ui::ReviewVersion {
                receipt_sequence: 0,
                retained_observations: 0,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            home_evidence: Default::default(),
            history_identity: None,
            pending_requests: Vec::new(),
        }
    }

    #[test]
    fn worker_permission_presentation_hides_capability_and_target_in_work_log_and_operations() {
        use agenturm_kernel::permission::{
            PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
        };
        const SECRET: &str = "private-worker-command-output";
        const TARGET: &str = "./private-worker-command-output/";
        let permission = |sequence, worker: Option<&str>, operation: &str| {
            let mut row = observation(
                sequence,
                ObservationKind::PermissionDecision(PermissionDecision {
                    request_id: None,
                    decision: PermissionDecisionKind::Allowed,
                    capability: SECRET.into(),
                    target: TARGET.into(),
                    scope: PermissionScope::Once,
                    origin: PermissionOrigin::User,
                }),
                Some("turn-1"),
            );
            row.identity.worker_id = worker.map(str::to_owned);
            row.identity.operation_id = Some(operation.into());
            row
        };
        let worker = permission(1, Some("worker-a"), "call-worker");
        let main = permission(2, None, "call-main");

        assert_eq!(describe_observation(&worker).1, "allowed · once");
        assert_eq!(
            describe_observation(&main).1,
            format!("allowed {SECRET} · {TARGET} · once")
        );

        let page = work_log::project_session(
            &[&worker, &main],
            agenturm_ui::WorkAgent::new("harness.codex", "session-a"),
            Default::default(),
            false,
        );
        assert_eq!(page.entries.len(), 2);
        let worker_entry = page
            .entries
            .iter()
            .find(|entry| entry.id.worker_id.is_some())
            .unwrap();
        assert_eq!(worker_entry.label, "Permission allowed · once");
        assert!(!worker_entry.filter_text().contains(SECRET));
        let main_entry = page
            .entries
            .iter()
            .find(|entry| entry.id.worker_id.is_none())
            .unwrap();
        assert_eq!(
            main_entry.label,
            format!("Permission allowed · {SECRET} · {TARGET}")
        );

        let table = work_log::evidence_table(&page, true);
        let worker_row = table
            .rows
            .iter()
            .zip(&table.work_log)
            .find(|(_, entry)| entry.id.worker_id.is_some())
            .unwrap()
            .0;
        assert!(worker_row.cells.iter().all(|cell| !cell.contains(SECRET)));
        assert!(
            worker_row
                .details
                .iter()
                .all(|row| !row.label.contains(SECRET) && !row.value.contains(SECRET))
        );
        let main_row = table
            .rows
            .iter()
            .zip(&table.work_log)
            .find(|(_, entry)| entry.id.worker_id.is_none())
            .unwrap()
            .0;
        assert!(main_row.cells.iter().any(|cell| cell.contains(SECRET)));
        assert!(
            main_row
                .details
                .iter()
                .all(|row| !row.value.contains(SECRET))
        );

        let worker_activity = activity_row(&worker, ViewScope::Session);
        assert_eq!(worker_activity.label, "Permission decision");
        assert!(worker_activity.value.contains("allowed · once"));
        assert!(!worker_activity.value.contains(SECRET));
        assert!(!worker_activity.value.contains(" · Worker"));
        let main_activity = activity_row(&main, ViewScope::Workspace);
        assert!(
            main_activity
                .value
                .contains(&format!("allowed {SECRET} · {TARGET} · once"))
        );

        let (metrics, summaries) = operation_rows(&[&worker, &main]);
        let permission_metrics: Vec<_> = metrics
            .iter()
            .filter(|row| row.label == "Permission decision")
            .collect();
        assert_eq!(permission_metrics.len(), 2);
        assert!(
            permission_metrics
                .iter()
                .any(|row| row.value.contains(SECRET))
        );
        assert!(
            permission_metrics
                .iter()
                .any(|row| !row.value.contains(SECRET) && row.value.contains("allowed · once"))
        );
        let worker_summary = summaries
            .iter()
            .find(|row| {
                row.identity
                    .as_ref()
                    .is_some_and(|id| id.worker_id.as_deref() == Some("worker-a"))
            })
            .unwrap();
        assert_eq!(worker_summary.tool, "Permission decision");
        assert!(
            worker_summary
                .evidence
                .iter()
                .all(|row| !row.label.contains(SECRET) && !row.value.contains(SECRET))
        );
        assert!(
            worker_summary
                .activity
                .iter()
                .all(|row| !row.label.contains(SECRET) && !row.value.contains(SECRET))
        );
        assert!(
            worker_summary
                .evidence
                .iter()
                .any(|row| row.value.contains("allowed · once"))
        );
        let main_summary = summaries
            .iter()
            .find(|row| {
                row.identity
                    .as_ref()
                    .is_some_and(|id| id.worker_id.is_none())
            })
            .unwrap();
        assert!(
            main_summary
                .evidence
                .iter()
                .any(|row| row.value.contains(SECRET))
        );
        assert!(main_summary.activity.is_empty());

        let mut snapshot = Snapshot {
            observations: vec![worker, main],
            ..Snapshot::default()
        };
        let panes = add_workspace_panes(&mut snapshot);
        let labels: Vec<_> = snapshot.panes[&panes.activity]
            .rows
            .iter()
            .filter(|row| row.label.starts_with("Permission allowed"))
            .map(|row| row.label.as_str())
            .collect();
        assert!(labels.contains(&"Permission allowed · once"));
        assert!(
            labels
                .iter()
                .any(|label| *label == format!("Permission allowed · {SECRET} · {TARGET}"))
        );
    }

    #[test]
    fn permission_history_is_session_and_worker_scoped_and_fails_closed() {
        use agenturm_kernel::permission::{
            PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
        };
        let decision = |sequence, session: &str, worker: &str, target: &str| {
            let mut row = observation(
                sequence,
                ObservationKind::PermissionDecision(PermissionDecision {
                    request_id: None,
                    decision: PermissionDecisionKind::Allowed,
                    capability: "write_files".into(),
                    target: target.into(),
                    scope: PermissionScope::Worker,
                    origin: PermissionOrigin::User,
                }),
                Some("turn-1"),
            );
            row.identity.session_id = Some(session.into());
            row.identity.worker_id = Some(worker.into());
            row
        };
        let mut selected = recorded_session("harness.codex", "session-a");
        selected.worker_id = Some("worker-a".into());
        let mut other_source = decision(5, "session-a", "worker-a", "./other-source/");
        other_source.harness_id = ExtensionId::parse("harness.other").unwrap();
        let mut snapshot = Snapshot {
            observations: vec![
                decision(1, "session-a", "worker-a", "./worker-a/"),
                decision(2, "session-a", "worker-b", "./worker-b/"),
                decision(3, "session-b", "worker-a", "./other-session/"),
                other_source,
            ],
            ..Snapshot::default()
        };
        let mut sibling_request = observation(
            4,
            ObservationKind::NativeRequest(agenturm_kernel::native_review::NativeRequest {
                request_id: "b".repeat(64),
                request_kind: agenturm_kernel::native_review::NativeRequestKind::Approval,
                state: agenturm_kernel::native_review::NativeRequestState::Requested,
            }),
            Some("turn-1"),
        );
        sibling_request.identity.worker_id = Some("worker-b".into());
        snapshot.observations.push(sibling_request);
        let panes = add_session_panes_for_view(
            &mut snapshot,
            &selected,
            Some(SessionView::Permissions),
            Coverage::Complete,
        );
        let rows = &snapshot.panes[panes.permissions.as_ref().unwrap()].rows;
        assert_eq!(
            rows[0],
            metric(
                "Allowed now",
                "Unknown · no authoritative effective-permission snapshot is recorded"
            )
        );
        assert_eq!(rows[1], metric("Decision history", "1 recorded decisions"));
        assert!(rows.iter().any(|row| row.value.contains("./worker-a/")));
        assert!(!rows.iter().any(|row| row.value.contains("./worker-b/")));
        assert!(!rows.iter().any(|row| row.label == "Observed requests"));
        assert!(
            !rows
                .iter()
                .any(|row| row.value.contains("./other-session/"))
        );

        assert!(!rows.iter().any(|row| row.value.contains("./other-source/")));

        selected.worker_id = None;
        let panes = add_session_panes_for_view(
            &mut snapshot,
            &selected,
            Some(SessionView::Permissions),
            Coverage::Complete,
        );
        let main = &snapshot.panes[panes.permissions.as_ref().unwrap()].rows;
        assert!(!main.iter().any(|row| row.label == "Observed requests"));
        assert!(!main.iter().any(|row| row.value.contains("./worker-a/")));

        let no_evidence = permission_rows(&[], &selected);
        assert!(no_evidence.iter().any(|row| {
            row.label == "Decision history"
                && row.value == "Grant history unavailable for this session"
        }));
    }

    #[test]
    fn declared_worker_links_keep_exact_parent_scope_and_page_coverage() {
        let source = ExtensionId::parse("harness.claude.worker-fixture").unwrap();
        let declaration = |time, child: &str, parent: Option<&str>, turn: &str, op: &str| {
            let mut row = observation(
                time,
                ObservationKind::WorkerSpawn(agenturm_kernel::WorkerSpawn {
                    child_worker_id: child.into(),
                }),
                Some(turn),
            );
            row.harness_id = source.clone();
            row.identity.worker_id = parent.map(str::to_owned);
            row.identity.operation_id = Some(op.into());
            row
        };
        let mut other_session = declaration(5, "outside-session", None, "turn-a", "call-a");
        other_session.identity.session_id = Some("session-b".into());
        let mut other_source = declaration(6, "outside-source", None, "turn-a", "call-a");
        other_source.harness_id = ExtensionId::parse("harness.claude.sibling").unwrap();
        let mut snapshot = Snapshot {
            observations: vec![
                declaration(1, "child-a", Some("parent-a"), "turn-a", "call-a"),
                declaration(2, "child-a", Some("parent-a"), "turn-a", "call-a"),
                declaration(3, "child-a", Some("parent-b"), "turn-b", "call-b"),
                declaration(4, "child-b", None, "turn-c", "call-c"),
                other_session,
                other_source,
            ],
            observations_truncated: true,
            ..Snapshot::default()
        };
        let panes = add_session_panes(
            &mut snapshot,
            &recorded_session(source.as_str(), "session-a"),
        );
        let overview = &snapshot.panes[&panes.overview].rows;
        assert!(overview.contains(&metric(
            "Coverage",
            "Partial · earlier observations omitted · unrecorded work is unknown"
        )));
        let details = &snapshot.panes[&panes.details].rows;
        assert!(details.contains(&metric("Declared child workers on page", "2")));
        let links = details
            .iter()
            .filter(|row| row.label == "Declared child worker")
            .map(|row| row.value.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            links,
            [
                "Parent worker recorded",
                "Parent worker recorded",
                "Parent worker unreported",
            ]
        );
        let activity = &panes.evidence[&panes.activity].rows;
        // Repeated declarations of one exact operation occurrence are one
        // work-log entry; exact parent/child identity lives in references.
        assert_eq!(activity.len(), 3);
        assert_eq!(
            &activity[0].cells[2..],
            &["Child worker declared", "Recorded"]
        );
        let work_log = &panes.evidence[&panes.activity].work_log;
        assert_eq!(work_log[0].id.worker_id.as_deref(), Some("parent-a"));
        assert_eq!(work_log[0].id.turn_id.as_deref(), Some("turn-a"));
        assert_eq!(work_log[0].id.operation_id.as_deref(), Some("call-a"));
        assert_eq!(work_log[0].id.invocation.event_id, "event-1");
        assert!(
            work_log[0]
                .reference_lines()
                .iter()
                .any(|line| line == "Turn  turn-a")
        );
        assert!(
            !activity[0]
                .details
                .iter()
                .any(|row| row.value.contains("parent-a")),
            "ordinary details hide exact worker ids"
        );
        assert_eq!(work_log[2].id.worker_id, None);
    }

    #[test]
    fn ordinary_evidence_hides_exact_keys_without_changing_details_or_links() {
        use agenturm_kernel::permission::{
            PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
        };
        const SESSION: &str = "6898aa8e-92bd-4cfe-8def-a8ac2f839136";
        const WORKER: &str = "eb65aa5a-9730-4dfa-982f-71d0dca50edf";
        const TURN: &str = "a711c85e-3051-4dc1-b1e4-f6ea232e7eff";
        let digest = "ef".repeat(32);
        let mut edit = observation(
            1,
            ObservationKind::FileChange(agenturm_kernel::FileChange {
                files: 2,
                digest: digest.clone(),
            }),
            Some(TURN),
        );
        edit.identity.session_id = Some(SESSION.into());
        edit.identity.worker_id = Some(WORKER.into());
        edit.identity.operation_id = Some(digest.clone());
        let mut decision = observation(
            2,
            ObservationKind::PermissionDecision(PermissionDecision {
                request_id: None,
                decision: PermissionDecisionKind::Allowed,
                capability: "write_files".into(),
                target: "./invoices/".into(),
                scope: PermissionScope::Once,
                origin: PermissionOrigin::User,
            }),
            Some(TURN),
        );
        decision.identity.clone_from(&edit.identity);
        let mut session = recorded_session("harness.codex", SESSION);
        session.worker_id = Some(WORKER.into());
        session.task_title = Some("Invoice rounding".into());
        let mut snapshot = Snapshot {
            observations: vec![edit, decision],
            ..Snapshot::default()
        };
        let panes = add_session_panes(&mut snapshot, &session);
        let review = panes.review.as_ref().unwrap();
        let permissions = panes.permissions.as_ref().unwrap();
        let activity = &panes.evidence[&panes.activity].rows[0];
        for value in [
            &panes.overview,
            &panes.activity,
            &panes.tools,
            review,
            permissions,
        ]
        .into_iter()
        .flat_map(|id| snapshot.panes[id].rows.iter().map(|row| row.value.as_str()))
        .chain(activity.cells.iter().map(String::as_str))
        {
            for key in [SESSION, WORKER, TURN, digest.as_str()] {
                assert!(!value.contains(key), "key in ordinary evidence: {value}");
            }
        }
        assert_eq!(
            snapshot.panes[review].rows[0],
            metric("Check timing", "No check recorded in this scope.")
        );
        assert!(snapshot.panes[review].rows.iter().any(|row| {
            row.label == "File change"
                && row
                    .value
                    .starts_with("2 reported targets · write unverified")
        }));
        assert!(snapshot.panes[permissions].rows.iter().any(|row| {
            row.label == "Allowed" && row.value.contains("./invoices/ · once · User")
        }));
        // Exact keys are references (`#`), never ordinary detail text.
        assert!(
            !activity
                .details
                .iter()
                .any(|row| row.value.contains(&digest) || row.value.contains(TURN))
        );
        let entry = &panes.evidence[&panes.activity].work_log[0];
        assert!(
            entry
                .reference_lines()
                .iter()
                .any(|line| *line == format!("Turn  {TURN}"))
        );
        assert!(
            entry
                .reference_lines()
                .iter()
                .any(|line| *line == format!("Operation  {digest}"))
        );
        let target = panes.tables[&panes.tools][0].identity.as_ref().unwrap();
        assert_eq!(target.session_id, SESSION);
        assert_eq!(target.worker_id.as_deref(), Some(WORKER));
        assert_eq!(target.turn_id.as_deref(), Some(TURN));
        assert_eq!(target.operation_id, digest);
        assert!(
            snapshot.panes[&panes.overview]
                .rows
                .iter()
                .any(|r| r.label == "Reported edits" && r.value.contains("2 reported targets"))
        );
        let steps = &panes.tables[&panes.tools][0].activity;
        assert_eq!(steps.len(), 1);
        assert!(steps[0].value.contains("2 files"));
        assert!(!steps[0].value.contains(&digest));
    }

    #[test]
    fn activity_is_chronological_and_review_keeps_work_result_and_recorded_turn_end() {
        let lifecycle = |time, turn, state: &str, reason: Option<&str>| {
            observation(
                time,
                ObservationKind::Lifecycle {
                    state: state.into(),
                    reason_code: reason.map(str::to_owned),
                },
                Some(turn),
            )
        };
        let mut raised = observation(
            2,
            ObservationKind::PullRequestRaised {
                repository: "owner/repo".into(),
                number: 42,
            },
            Some("turn-1"),
        );
        raised.identity.operation_id = Some("pr-call".into());
        let mut edit = observation(
            10,
            ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                added: 1,
                updated: 2,
                deleted: 0,
                moved: 0,
            }),
            Some("turn-2"),
        );
        edit.identity.operation_id = Some("edit-call".into());
        let mut other_edit = edit.clone();
        other_edit.identity.session_id = Some("session-b".into());
        let mut other_session = lifecycle(7, "turn-1", "completed", Some("other"));
        other_session.identity.session_id = Some("session-b".into());
        let mut other_source = lifecycle(8, "turn-1", "completed", Some("another"));
        other_source.harness_id = ExtensionId::parse("harness.pi").unwrap();
        let mut same_turn_different_worker = lifecycle(9, "turn-1", "completed", Some("worker"));
        same_turn_different_worker.identity.worker_id = Some("worker-1".into());
        let mut snapshot = Snapshot {
            observations: vec![
                other_session,
                lifecycle(5, "turn-2", "running", None),
                lifecycle(3, "turn-1", "interrupted", Some("codex_task_aborted")),
                raised,
                tool(1, "shell", "started", Some("turn-1")),
                observation(
                    4,
                    ObservationKind::Check {
                        category: "lint".into(),
                        result: "failed".into(),
                    },
                    Some("turn-1"),
                ),
                other_source,
                same_turn_different_worker,
                edit,
                other_edit,
                observation(
                    6,
                    ObservationKind::Diagnostic {
                        code: "kiro_error".into(),
                        severity: "error".into(),
                    },
                    Some("turn-2"),
                ),
            ],
            observations_truncated: true,
            ..Snapshot::default()
        };
        add_session_panes(
            &mut snapshot,
            &recorded_session("harness.codex", "session-a"),
        );

        let activity = &pane(&snapshot, "activity").rows;
        assert_eq!(
            activity
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            [
                "Shell command",
                "Opened PR owner/repo#42",
                "lint · failed",
                "kiro_error · error",
                "Edit · 1 added · 2 updated"
            ]
        );
        assert!(
            activity
                .iter()
                .all(|row| !row.value.contains("other") && !row.value.contains("another"))
        );
        let review = &pane(&snapshot, "review").rows;
        assert_eq!(
            review
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            [
                "Check timing",
                "Coverage",
                "Tool",
                "Work result",
                "Check",
                "Error",
                "Reported edit"
            ]
        );
        assert_eq!(review[0].value, "No later check recorded on this page.");
        assert!(review[1].value.starts_with("Partial history"));
        for expected in [
            "https://github.com/owner/repo/pull/42",
            "interrupted",
            "codex_task_aborted",
        ] {
            assert!(review[3].value.contains(expected));
        }
        for expected in ["1 added", "2 updated"] {
            assert!(review[6].value.contains(expected));
        }
        for row in activity.iter().chain(review) {
            for key in ["turn-1", "turn-2", "edit-call", "pr-call"] {
                assert!(!row.value.contains(key));
            }
        }
        assert!(pane(&snapshot, "overview").rows.iter().any(
            |row| row.label == "Coverage" && row.value.contains("earlier observations omitted")
        ));
    }

    #[test]
    fn review_chronology_keeps_selected_owners_and_exact_turn_reveal_targets() {
        let check = |time, category: &str, result: &str, turn| {
            let mut row = observation(
                time,
                ObservationKind::Check {
                    category: category.into(),
                    result: result.into(),
                },
                turn,
            );
            row.identity.worker_id = Some("selected".into());
            row
        };
        let mut session = recorded_session("harness.codex", "session-a");
        session.worker_id = Some("selected".into());
        let turn = agenturm_ui::RecordedTurn {
            harness_id: session.harness_id.clone(),
            session_id: session.session_id.clone(),
            worker_id: session.worker_id.clone(),
            turn_id: "turn-1".into(),
            snapshot_id: session.snapshot_id,
            observed_at_unix_ns: 0,
            lifecycle: None,
        };
        let fail = check(1, "test", "failed", Some("turn-1"));
        let mut pass = check(2, "test", "passed", Some("turn-1"));
        pass.revision = 1;
        let mut change = observation(
            3,
            ObservationKind::FileChange(agenturm_kernel::FileChange {
                files: 1,
                digest: "a".repeat(64),
            }),
            Some("turn-1"),
        );
        change.identity.worker_id = session.worker_id.clone();
        let mut old_revision = check(8, "obsolete", "failed", Some("turn-1"));
        old_revision.event_id.clone_from(&pass.event_id);
        let mut sibling = check(7, "sibling", "unknown", Some("turn-1"));
        sibling.identity.worker_id = Some("other-worker".into());
        let mut other_source = check(8, "foreign", "failed", Some("turn-1"));
        other_source.harness_id = ExtensionId::parse("harness.pi").unwrap();
        other_source.event_id.clone_from(&change.event_id);
        let session_only = check(5, "session-only", "passed", None);
        let other_turn = check(6, "other-turn", "passed", Some("turn-2"));
        let mut snapshot = Snapshot {
            observations: vec![
                sibling,
                other_source,
                change.clone(),
                fail.clone(),
                old_revision,
                pass.clone(),
            ],
            ..Snapshot::default()
        };
        let session_pane = add_session_panes_for_view(
            &mut snapshot,
            &session,
            Some(SessionView::Review),
            Coverage::Complete,
        )
        .review
        .unwrap();
        let rows = &snapshot.panes[&session_pane].rows;
        assert_eq!(rows[0].value, "No later check recorded in this scope.");
        assert_eq!(rows.len(), 4);
        for (row, value) in rows[1..].iter().zip([
            "test · failed",
            "test · passed",
            "1 reported target · write unverified",
        ]) {
            assert!(row.value.starts_with(value), "{row:?}");
        }
        let older_pane = add_session_panes_for_view(
            &mut snapshot,
            &session,
            Some(SessionView::Review),
            Coverage::Partial,
        )
        .review
        .unwrap();
        assert_eq!(
            snapshot.panes[&older_pane].rows[0].value,
            "No later check recorded on this page."
        );
        assert!(!snapshot.observations_truncated);
        let historical = add_session_panes_for_view(
            &mut snapshot,
            &session,
            Some(SessionView::Review),
            Coverage::Historical,
        )
        .review
        .unwrap();
        let rows = &snapshot.panes[&historical].rows;
        assert_eq!(rows[0].value, "No later check recorded on this page.");
        assert!(rows[1].value.contains("may be superseded"));

        snapshot.observations.extend([session_only, other_turn]);
        let (rows, table, targets) = turn_review_rows(&snapshot, &turn, None, Coverage::Complete);
        assert!(
            rows[1]
                .value
                .contains("No later check recorded in this scope.")
        );
        assert_eq!(table.rows.len(), 3);
        assert_eq!(table.rows[0].cells, ["Check", "test · failed"]);
        assert_eq!(table.rows[1].cells, ["Check", "test · passed"]);
        assert_eq!(
            table.rows[2].cells,
            ["File change", "1 reported target · write unverified"]
        );
        assert_eq!(targets.selected, Some(2));
        assert_eq!(
            targets.events,
            [(fail.event_id, 0), (pass.event_id, 1), (change.event_id, 0)]
        );
        let (older_rows, _, _) = turn_review_rows(&snapshot, &turn, None, Coverage::Partial);
        assert!(
            older_rows[1]
                .value
                .contains("No later check recorded on this page.")
        );
        let (history_rows, _, _) = turn_review_rows(&snapshot, &turn, None, Coverage::Historical);
        assert!(history_rows[1].value.contains("historical evidence"));
        assert!(!history_rows[1].value.contains("test passed"));
        assert!(history_rows[2].value.contains("may be superseded"));
    }

    #[test]
    fn review_continuation_excludes_a_superseded_check_before_paging() {
        use crate::{
            AgenturmApp, HistorySelection, INSPECT_PAGE_SIZE, Store, load_workspace_history,
        };
        use agenturm_kernel::{ObservationQuery, ObservationStore};
        let mut store = Store::open(":memory:").unwrap();
        let mut app = AgenturmApp::empty_composition();
        let db = std::path::Path::new("unused.sqlite");
        let session_id = "session-a";
        let source = "harness.codex";
        let turn_id = "turn-1";
        let old_pass = observation(
            1,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
            Some(turn_id),
        );
        let mut edit = observation(
            2,
            ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                updated: 1,
                ..Default::default()
            }),
            Some(turn_id),
        );
        edit.identity.operation_id = Some("edit".into());
        let filler_end = INSPECT_PAGE_SIZE as u64 + 2;
        let mut rows = vec![old_pass.clone(), edit];
        rows.extend((3..filler_end).map(|time| {
            observation(
                time,
                ObservationKind::Activity {
                    category: "other".into(),
                },
                Some(turn_id),
            )
        }));
        store.commit(source, None, "page-one", &rows).unwrap();
        let correction = Observation {
            revision: 1,
            event_id: old_pass.event_id.clone(),
            ..observation(
                filler_end,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "failed".into(),
                },
                Some(turn_id),
            )
        };
        store
            .commit(source, Some("page-one"), "page-two", &[correction])
            .unwrap();
        let mut session = recorded_session(source, session_id);
        session.snapshot_id = store
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id;
        let session_review = HistorySelection::Session(session.clone(), SessionView::Review);
        let recent =
            load_workspace_history(&mut app, &store, db, session_review.clone(), None, false)
                .unwrap();
        assert!(
            recent
                .snapshot
                .observations
                .iter()
                .any(|row| row.event_id == old_pass.event_id && row.revision == 1)
        );
        let before = *recent.features.continuation.unwrap();
        let older = load_workspace_history(
            &mut app,
            &store,
            db,
            session_review,
            Some(before.clone()),
            false,
        )
        .unwrap();
        assert!(!older.snapshot.observations_truncated);
        let rows = &older.snapshot.panes[older.initial_pane.as_ref().unwrap()].rows;
        assert!(rows.iter().all(|row| row.label != "Check"));
        assert!(
            rows.iter()
                .any(|row| row.value == "No check recorded on this page.")
        );
        assert!(rows.iter().any(|row| row.value.contains("Partial history")));

        let exact = load_workspace_history(
            &mut app,
            &store,
            db,
            HistorySelection::TurnReview(Box::new(agenturm_ui::RecordedTurn {
                harness_id: session.harness_id,
                session_id: session.session_id,
                worker_id: None,
                turn_id: turn_id.into(),
                snapshot_id: session.snapshot_id,
                observed_at_unix_ns: 0,
                lifecycle: None,
            })),
            Some(before),
            false,
        )
        .unwrap();
        let table = &exact.evidence_tables[exact.initial_pane.as_ref().unwrap()];
        assert!(
            table
                .rows
                .iter()
                .all(|row| row.cells.first().is_none_or(|kind| kind != "Check"))
        );
        assert!(table.context.iter().any(|row| {
            row.label == "Checks and edits"
                && row.value.starts_with("No check recorded on this page.")
        }));
        assert!(
            table
                .context
                .iter()
                .any(|row| row.value.contains("Partial history"))
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn compact_review_falls_back_to_labeled_historical_evidence() {
        use crate::{AgenturmApp, HistorySelection, Store, load_workspace_history};
        use agenturm_kernel::ObservationQuery;
        use agenturm_store::{
            CompactStore, ObservationBatch, ObservationIdentity as StoredIdentity,
            ObservationKind as StoredKind, StoredObservation, StoredScope,
        };
        use std::path::Path;

        struct TempRoot(std::path::PathBuf);
        impl Drop for TempRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = TempRoot(std::env::temp_dir().join(format!(
            "agenturm-app-compact-review-{}-{nonce}",
            std::process::id()
        )));
        std::fs::create_dir(&root.0).unwrap();
        let db = root.0.join("compact.sqlite");
        let check = |revision, at, result: &str| StoredObservation {
            event_id: "event-check".into(),
            revision,
            identity: StoredIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-a".into()),
                worker_id: None,
                turn_id: Some("turn-1".into()),
                operation_id: None,
            },
            observed_at_unix_ns: at,
            kind: StoredKind::Check {
                category: "test".into(),
                result: result.into(),
            },
        };
        let first = ObservationBatch::new_deterministic(
            "harness.codex",
            None,
            "cursor-1",
            vec![check(0, 1, "failed")],
        )
        .unwrap();
        let second = ObservationBatch::new_deterministic(
            "harness.codex",
            Some("cursor-1".into()),
            "cursor-2",
            vec![check(1, 2, "passed")],
        )
        .unwrap();
        {
            let mut compact = CompactStore::create_fresh(&db).unwrap();
            compact.admit_batch(&first).unwrap();
            compact.admit_batch(&second).unwrap();
        }
        let store = Store::open(&db).unwrap();
        let snapshot_id = store
            .query_observations(&ObservationQuery::latest(10))
            .unwrap()
            .snapshot_id;
        let mut app = AgenturmApp::empty_composition();
        let db_path = Path::new("unused.sqlite");
        let mut session = recorded_session("harness.codex", "session-a");
        session.snapshot_id = snapshot_id;

        let session_page = load_workspace_history(
            &mut app,
            &store,
            db_path,
            HistorySelection::Session(session.clone(), SessionView::Review),
            None,
            false,
        )
        .unwrap();
        let pane = session_page.initial_pane.as_ref().unwrap();
        let rows = &session_page.snapshot.panes[pane].rows;
        assert!(rows.iter().any(|row| {
            row.label == "Coverage"
                && row
                    .value
                    .contains("revisions on this page may be superseded")
        }));
        assert!(
            rows.iter()
                .any(|row| row.label == "Check" && row.value.contains("test · passed"))
        );

        let pinned = agenturm_ui::PinnedReviewQuery {
            anchor: agenturm_ui::WorkAnchor {
                source: "harness.codex".into(),
                session: "session-a".into(),
                worker: None,
                turn: None,
            },
            snapshot_id,
            history_identity: store.history_identity().unwrap(),
            version: None,
            before: None,
            include_reviews: false,
            all_workers: true,
            events: session_page
                .snapshot
                .observations
                .iter()
                .map(|row| agenturm_kernel::ObservationPosition {
                    observed_at_unix_ns: row.observed_at_unix_ns,
                    harness_id: row.harness_id.as_str().into(),
                    event_id: row.event_id.clone(),
                    revision: row.revision,
                    snapshot_id,
                })
                .collect(),
        };
        let receipt =
            crate::review_receipt_for_scope(&store, db_path, &pinned, "json", None).unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&receipt).unwrap();
        assert_eq!(receipt["coverage"]["historical"], true);
        assert_eq!(receipt["coverage"]["current_revisions"], false);
        assert!(
            receipt["coverage"]["note"]
                .as_str()
                .unwrap()
                .contains("may be superseded")
        );
        let markdown =
            crate::review_receipt_for_scope(&store, db_path, &pinned, "markdown", None).unwrap();
        assert!(
            markdown.contains("Historical records · revisions on this page may be superseded.")
        );

        let turn_page = load_workspace_history(
            &mut app,
            &store,
            db_path,
            HistorySelection::TurnReview(Box::new(agenturm_ui::RecordedTurn {
                harness_id: session.harness_id.clone(),
                session_id: session.session_id.clone(),
                worker_id: None,
                turn_id: "turn-1".into(),
                snapshot_id,
                observed_at_unix_ns: 0,
                lifecycle: None,
            })),
            None,
            false,
        )
        .unwrap();
        let table = &turn_page.evidence_tables[turn_page.initial_pane.as_ref().unwrap()];
        assert!(table.context.iter().any(|row| {
            row.label == "Reported state"
                && row
                    .value
                    .contains("Current outcome unavailable from this reader")
        }));
        let summary = table
            .context
            .iter()
            .find(|row| row.label == "Checks and edits")
            .unwrap();
        assert!(summary.value.contains("historical evidence"));
        assert!(!summary.value.contains("test passed"));
        assert!(
            table
                .context
                .iter()
                .any(|row| { row.label == "Coverage" && row.value.contains("may be superseded") })
        );
    }

    #[test]
    fn exact_turn_review_reports_read_failure_instead_of_empty_evidence() {
        use crate::{AgenturmApp, HistorySelection, Store, load_workspace_history};
        let store = Store::open(":memory:").unwrap();
        let result = load_workspace_history(
            &mut AgenturmApp::empty_composition(),
            &store,
            std::path::Path::new("unused.sqlite"),
            HistorySelection::TurnReview(Box::new(agenturm_ui::RecordedTurn {
                harness_id: "harness.codex".into(),
                session_id: "session-a".into(),
                worker_id: None,
                turn_id: "turn-1".into(),
                snapshot_id: agenturm_kernel::ReadSnapshot::from(1),
                observed_at_unix_ns: 0,
                lifecycle: None,
            })),
            None,
            false,
        );
        let Err(error) = result else {
            panic!("failed turn history must not return a Review pane");
        };
        assert!(error.starts_with("History unavailable · "), "{error}");
    }

    #[test]
    fn mcp_and_operation_panes_require_exact_durable_evidence() {
        let mut snapshot = Snapshot {
            observations: vec![
                tool(1, "mcp", "started", Some("turn-1")),
                tool(2, "mcp", "failed", None),
                tool(3, "shell", "started", Some("turn-2")),
            ],
            ..Snapshot::default()
        };
        snapshot.observations[2].identity.operation_id = Some("shell-call".into());
        add_session_panes(
            &mut snapshot,
            &recorded_session("harness.codex", "session-a"),
        );

        let mcp = &pane(&snapshot, "mcp").rows;
        assert_eq!(mcp.len(), 2);
        assert!(mcp.iter().all(|row| row.value.contains(" · mcp · ")));
        let operations = &pane(&snapshot, "operations").rows;
        assert_eq!(
            operations
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            ["Tool", "Tool", "Tool"]
        );
        assert_eq!(operations[0].label, "Tool");
        assert!(operations[0].value.contains("started"));
        assert!(operations[1].value.contains("failed"));
        assert!(operations[2].value.contains("started"));

        let mut ambiguous = snapshot.observations[..2].to_vec();
        ambiguous.push(tool(3, "shell", "started", Some("turn-2")));
        let mut snapshot = Snapshot {
            observations: ambiguous,
            ..Snapshot::default()
        };
        add_session_panes(
            &mut snapshot,
            &recorded_session("harness.codex", "session-a"),
        );
        let ambiguous_operations = &pane(&snapshot, "operations").rows;
        assert_eq!(ambiguous_operations.len(), 3);
        assert!(
            ambiguous_operations
                .iter()
                .all(|row| row.label == "Tool")
        );

        let mut empty = Snapshot::default();
        add_session_panes(&mut empty, &recorded_session("harness.codex", "session-a"));
        assert_eq!(empty.panes.len(), 9);
        let overview = &pane(&empty, "overview").rows;
        assert!(
            overview
                .iter()
                .any(|row| row.label == "Work"
                    && row.value.contains("No recorded work on this page"))
        );
        assert!(
            overview
                .iter()
                .any(|row| row.label == "Open" && row.value.contains("Prompts"))
        );
        assert!(
            !overview
                .iter()
                .any(|row| row.label == "Latest attributable progress" || row.label == "Usage")
        );
        assert_eq!(pane(&empty, "details").rows[1].value, "session-a");
        assert!(
            pane(&empty, "activity").rows[0]
                .value
                .starts_with("No recorded work")
        );
    }

    #[test]
    fn session_panes_keep_existing_extension_panes_under_colliding_ids() {
        let extension_id = ExtensionId::parse("app.session-overview").unwrap();
        let extension = PaneModel {
            title: "External pane".into(),
            rows: Vec::new(),
        };
        let mut snapshot = Snapshot::default();
        snapshot
            .panes
            .insert(extension_id.clone(), extension.clone());
        let panes = add_session_panes(
            &mut snapshot,
            &recorded_session("harness.codex", "session-a"),
        );
        assert_ne!(panes.overview, extension_id);
        assert_eq!(snapshot.panes[&extension_id], extension);
        assert_eq!(snapshot.panes[&panes.overview].title, "Session overview");
        assert_eq!(snapshot.panes[&panes.details].title, "Session details");
        assert_eq!(snapshot.panes[&panes.activity].title, "Work log");
        assert_eq!(
            snapshot.panes[panes.review.as_ref().unwrap()].title,
            "Review"
        );
        assert_eq!(snapshot.panes[panes.usage.as_ref().unwrap()].title, "Usage");
    }

    #[test]
    fn overview_only_prepares_shared_inspector_sections() {
        let session = recorded_session("harness.codex", "session-a");
        let mut snapshot = Snapshot::default();
        let panes = add_session_panes_for_view(
            &mut snapshot,
            &session,
            Some(SessionView::Overview),
            Coverage::Complete,
        );
        assert!(panes.mcp.is_none() && panes.usage.is_none() && panes.review.is_none());
        assert!(panes.permissions.is_none() && panes.changes.is_none());
        for id in [
            &panes.overview,
            &panes.details,
            &panes.tools,
            &panes.activity,
        ] {
            assert!(snapshot.panes.contains_key(id));
        }
        let mut snapshot = Snapshot::default();
        let panes = add_session_panes_for_view(
            &mut snapshot,
            &session,
            Some(SessionView::Mcp),
            Coverage::Complete,
        );
        assert!(panes.mcp.is_some());
        assert!(panes.usage.is_none() && panes.review.is_none());
    }

    #[test]
    fn workspace_panes_scope_operations_and_keep_currency_credit_and_token_units_separate() {
        let mut elsewhere = tool(2, "mcp", "failed", Some("turn-1"));
        elsewhere.harness_id = ExtensionId::parse("harness.pi").unwrap();
        let mut other_session = tool(3, "mcp", "succeeded", Some("turn-1"));
        other_session.identity.session_id = Some("session-b".into());
        let mut gap = observation(
            4,
            ObservationKind::Diagnostic {
                code: "possible_source_gap".into(),
                severity: "warning".into(),
            },
            None,
        );
        gap.identity = ObservationIdentity::source();
        let inputs = observation(
            5,
            ObservationKind::Usage {
                input_tokens: Some(0),
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: None,
            },
            Some("turn-1"),
        );
        let credits = observation(6, ObservationKind::CreditUsage { nanocredits: 123 }, None);
        let usd = observation(
            7,
            ObservationKind::ReportedCost(agenturm_kernel::ReportedCost {
                currency: "USD".into(),
                nanounits: 0,
                span: None,
                native_origin: None,
            }),
            None,
        );
        let eur = observation(
            8,
            ObservationKind::ReportedCost(agenturm_kernel::ReportedCost {
                currency: "EUR".into(),
                nanounits: 1_234_567_890,
                span: None,
                native_origin: None,
            }),
            None,
        );
        let mut snapshot = Snapshot {
            observations: vec![
                eur,
                usd,
                credits,
                gap,
                other_session,
                elsewhere,
                tool(1, "shell", "started", Some("turn-1")),
                inputs,
            ],
            ..Snapshot::default()
        };
        let panes = add_workspace_panes(&mut snapshot);
        // Work log: usage, credits and costs produce no rows; the three
        // tool operations and one diagnostic remain, chronologically.
        assert_eq!(snapshot.panes[&panes.activity].rows.len(), 4);
        assert!(
            panes.evidence[&panes.activity]
                .work_log
                .iter()
                .all(
                    |entry| !matches!(entry.action, agenturm_ui::WorkLogAction::Diagnostic)
                        || entry.label.starts_with("possible_source_gap")
                )
        );
        assert_eq!(snapshot.panes[&panes.mcp].rows.len(), 2);
        let findings = &snapshot.panes[&panes.findings].rows;
        assert_eq!(findings.len(), 1);
        assert!(findings[0].value.contains("possible_source_gap"));
        let groups: Vec<_> = snapshot.panes[&panes.operations]
            .rows
            .iter()
            .filter(|row| row.label == "Operation")
            .map(|row| row.value.as_str())
            .collect();
        assert!(groups.is_empty());
        let table = &panes.evidence[&panes.usage];
        assert_eq!(
            table
                .rows
                .iter()
                .map(|row| row.cells[3].as_str())
                .collect::<Vec<_>>(),
            ["tokens", "credits", "USD", "EUR"]
        );
        assert_eq!(table.rows[0].cells[2], "input 0");
        assert_eq!(table.rows[2].cells[2], "0 USD");
        let diagnostic = &panes.evidence[&panes.findings].rows[0];
        assert_eq!(&diagnostic.cells[..2], ["warning", "possible_source_gap"]);
        assert!(
            diagnostic
                .details
                .iter()
                .any(|row| row == &metric("Event", "event-4"))
        );
        let usage = &snapshot.panes[&panes.usage].rows;
        assert_eq!(usage.len(), 4);
        assert!(usage[0].value.ends_with(" · input 0"));
        assert!(!usage[0].value.contains("output"));
        assert!(usage[1].value.contains("0.000000123 credits"));
        assert!(!usage[1].value.contains("turn "));
        assert_eq!(usage[2].label, "Reported cost");
        assert!(usage[2].value.ends_with(" · 0 USD"));
        assert!(usage[3].value.ends_with(" · 1.23456789 EUR"));
    }
    #[test]
    fn session_overview_and_details_keep_human_context_and_exact_identity_apart() {
        let mut session = recorded_session("harness.codex", "session-a");
        session.worker_id = Some("worker-1".into());
        session.task_title = Some("Implement payments retry".into());
        session.project_path = Some("/work/payments-api".into());
        session.project_origin = Some(agenturm_ui::ProjectOrigin::NativeRecordedWorkspace);
        session.state = Some("failed".into());
        session.reason = Some("tool_error".into());
        session.updated_at_unix_ns = 5_000_000_000;
        session.reviewed = true;
        session.review_version = agenturm_ui::ReviewVersion {
            receipt_sequence: 9,
            retained_observations: 4,
        };
        let usage = ObservationKind::Usage {
            input_tokens: Some(10),
            output_tokens: Some(20),
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: Some(30),
        };
        let mut snapshot = Snapshot {
            observations: vec![
                observation(
                    1,
                    ObservationKind::Message {
                        role: "user".into(),
                    },
                    Some("turn-1"),
                ),
                observation(
                    2,
                    ObservationKind::Check {
                        category: "cargo test".into(),
                        result: "passed".into(),
                    },
                    Some("turn-1"),
                ),
                observation(
                    3,
                    ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                        added: 2,
                        updated: 1,
                        deleted: 0,
                        moved: 0,
                    }),
                    Some("turn-1"),
                ),
                observation(4, usage, Some("turn-1")),
                observation(
                    5,
                    ObservationKind::Check {
                        category: "cargo clippy".into(),
                        result: "failed".into(),
                    },
                    Some("turn-1"),
                ),
                observation(
                    6,
                    ObservationKind::Diagnostic {
                        code: "tool_error".into(),
                        severity: "error".into(),
                    },
                    Some("turn-1"),
                ),
                observation(
                    7,
                    ObservationKind::Lifecycle {
                        state: "failed".into(),
                        reason_code: Some("tool_error".into()),
                    },
                    Some("turn-1"),
                ),
            ],
            observations_truncated: true,
            ..Snapshot::default()
        };
        for row in &mut snapshot.observations {
            row.identity.worker_id = Some("worker-1".into());
        }
        let panes = add_session_panes(&mut snapshot, &session);

        let overview = &snapshot.panes[&panes.overview].rows;
        let value = |label: &str| {
            overview
                .iter()
                .find(|row| row.label == label)
                .map(|row| row.value.as_str())
                .unwrap_or("")
        };
        assert!(value("Failure").contains("Agent turn failed"));
        assert!(value("Failure").contains("tool_error"));
        assert!(value("Failure").contains("Check failed"));
        assert!(
            value("Recent work").is_empty(),
            "failure already leads the page"
        );
        assert!(value("Reported edits").contains("reported edit"));
        assert!(value("Reported edits").contains("at least 2"));
        assert!(value("Reported edits").contains("write unverified"));
        assert_eq!(value("Checks"), "Failed · other");
        assert_eq!(value("Outcome"), "Agent failed · tool_error");
        assert_eq!(
            value("Coverage"),
            "Partial · earlier observations omitted · unrecorded work is unknown"
        );
        for technical in [
            "Recorded turns on page",
            "Latest attributable progress",
            "File edits",
            "Failures",
            "Usage",
            "Evidence coverage",
        ] {
            assert!(
                value(technical).is_empty(),
                "{technical} belongs to Details"
            );
        }
        assert!(value("Open").contains("Prompts"));

        let details = &snapshot.panes[&panes.details].rows;
        let details_value = |label: &str| {
            details
                .iter()
                .find(|row| row.label == label)
                .map(|row| row.value.as_str())
                .unwrap_or("")
        };
        assert_eq!(details_value("Source"), "harness.codex");
        assert_eq!(details_value("Session"), "session-a");
        assert_eq!(details_value("Worker"), "worker-1");
        assert_eq!(details_value("Task title"), "Implement payments retry");
        assert_eq!(details_value("Project"), "/work/payments-api");
        assert_eq!(details_value("Project source"), "Native session workspace");
        assert_eq!(details_value("Recorded state"), "failed");
        assert_eq!(details_value("Recorded reason"), "tool_error");
        assert_eq!(details_value("Review state"), "Reviewed for this record");
        assert!(details_value("Review evidence").contains("sequence 9"));
        assert_eq!(
            details_value("History identity"),
            "History identity unreported"
        );
        assert!(details_value("Capture policy").contains("require a current grant"));
        assert!(details_value("Diagnostics").starts_with("3 recorded failure signals"));
        assert!(!details_value("Last recorded update").is_empty());
        assert!(!details_value("Latest observation").is_empty());
        assert!(!details_value("Latest turn evidence").is_empty());
        assert!(!details_value("Latest action evidence").is_empty());
        assert!(details_value("Recorded turns on page").contains('1'));
        assert!(details_value("Checks").contains("2 checks · 1 failed"));
        assert!(details_value("Checks").contains("cargo clippy failed"));
        assert!(details_value("File edits").contains("+2 ~1 -0 moved 0"));
        assert!(details_value("Usage coverage").contains("total 30"));
        assert!(details_value("Usage coverage").contains("cache read unreported"));
        assert!(details_value("Usage coverage").contains("unreported fields stay unknown"));
    }
}

#[cfg(test)]
mod v2_g04_tests;
