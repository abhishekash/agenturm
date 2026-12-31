//! Typed Home decision-health projection.
//!
//! This adapter maps existing ER-10 capture diagnostics and recorded agent
//! outcomes into the safe, bounded UI health model. Collector trouble and
//! agent failures are built from disjoint inputs and stay in separate lists.
//! Raw source/session/worker/turn/event identifiers, failure messages and
//! workspace paths never enter the UI model: only caller-supplied safe labels
//! (or neutral fallbacks) are used. No source is probed, no collection starts
//! and no capture or content grant changes.

#![allow(dead_code)] // Wired into the Home health strip/detail by the integration owner.

use std::collections::{BTreeMap, BTreeSet};

use agenturm_kernel::evidence_contracts::CaptureClass;
use agenturm_kernel::work_summary::{CoverageState, OutcomeState, SummaryValue, WorkSummary};
use agenturm_kernel::{ExtensionId, Snapshot};
use agenturm_ui::RecordedSession;
use agenturm_ui::decision_health::{
    AgentFailureItem, CollectorCondition, CollectorHealthIssue, DecisionHealthModel,
    DecisionHealthState, HealthCoverage, HealthFreshness, MAX_DISPLAYED_AGENT_FAILURES,
    MAX_DISPLAYED_COLLECTOR_ISSUES,
};

use crate::capture_diagnostics::{
    CaptureDiagnosticsReport, CaptureScopeDiagnostics, DiagnosticsConditionKind,
    capture_diagnostics,
};
use crate::session_evidence::capture_quality::CaptureDiagnostics;

/// Safe owner labels (task title, project basename, runtime label) for one
/// exact source/session/worker scope. Raw identifiers and paths do not belong
/// here.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct HealthOwnerLabel {
    pub task: Option<String>,
    pub project: Option<String>,
    pub runtime: Option<String>,
}

impl HealthOwnerLabel {
    pub(crate) fn new(task: Option<&str>, project: Option<&str>, runtime: Option<&str>) -> Self {
        Self {
            task: task.map(str::to_owned),
            project: project.map(str::to_owned),
            runtime: runtime.map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct HealthOwnerKey {
    source_id: ExtensionId,
    session_id: String,
    worker_id: Option<String>,
}

/// Safe display-label lookup keyed internally by exact identity. The lookup
/// keys never leave the app crate; projected models contain labels only.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DecisionHealthLabels {
    sources: BTreeMap<ExtensionId, String>,
    owners: BTreeMap<HealthOwnerKey, HealthOwnerLabel>,
}

impl DecisionHealthLabels {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn insert_source(&mut self, source_id: ExtensionId, label: impl Into<String>) {
        self.sources.insert(source_id, label.into());
    }

    pub(crate) fn insert_owner(
        &mut self,
        source_id: ExtensionId,
        session_id: impl Into<String>,
        worker_id: Option<&str>,
        label: HealthOwnerLabel,
    ) {
        self.owners.insert(
            HealthOwnerKey {
                source_id,
                session_id: session_id.into(),
                worker_id: worker_id.map(str::to_owned),
            },
            label,
        );
    }

    /// Add labels from one recorded session row, following the same safe
    /// display rules as the evidence inbox: human task title, project
    /// basename only (and only for an explicitly linked project), and the
    /// runtime display label. Raw paths and identifiers are never copied.
    pub(crate) fn insert_recorded_session(&mut self, row: &RecordedSession) {
        let Ok(source_id) = ExtensionId::parse(row.harness_id.clone()) else {
            return;
        };
        let runtime = row.provider_label().trim().to_owned();
        if !runtime.is_empty() {
            self.sources.insert(source_id.clone(), runtime.clone());
        }
        let task = row
            .task_title
            .as_deref()
            .map(agenturm_ui::human_task_title)
            .map(|title| title.trim().to_owned())
            .filter(|title| !title.is_empty());
        let project = if row.project_origin.is_some() {
            row.project_path.as_deref().and_then(project_display_label)
        } else {
            None
        };
        self.insert_owner(
            source_id,
            row.session_id.clone(),
            row.worker_id.as_deref(),
            HealthOwnerLabel {
                task,
                project,
                runtime: (!runtime.is_empty()).then_some(runtime),
            },
        );
    }

    fn source_name(&self, source_id: &ExtensionId) -> Option<&str> {
        self.sources.get(source_id).map(String::as_str)
    }

    fn owner(
        &self,
        source_id: &ExtensionId,
        session_id: &str,
        worker_id: Option<&str>,
    ) -> Option<&HealthOwnerLabel> {
        if let Some(worker_id) = worker_id {
            let exact = HealthOwnerKey {
                source_id: source_id.clone(),
                session_id: session_id.to_owned(),
                worker_id: Some(worker_id.to_owned()),
            };
            if let Some(label) = self.owners.get(&exact) {
                return Some(label);
            }
        }
        let session = HealthOwnerKey {
            source_id: source_id.clone(),
            session_id: session_id.to_owned(),
            worker_id: None,
        };
        self.owners.get(&session)
    }
}

/// Display-only project basename. Raw workspace paths never enter the model.
pub(crate) fn project_display_label(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains('\\') {
        return None;
    }
    let name = std::path::Path::new(trimmed).file_name()?.to_string_lossy();
    let name = name.trim();
    (!name.is_empty() && !name.chars().any(char::is_control)).then(|| name.to_owned())
}

fn safe_display_label(candidate: Option<&str>, fallback: &str, raw_ids: &[&str]) -> String {
    safe_optional_label(candidate, raw_ids).unwrap_or_else(|| fallback.to_owned())
}

fn safe_optional_label(candidate: Option<&str>, raw_ids: &[&str]) -> Option<String> {
    let trimmed = candidate.map(str::trim).filter(|value| !value.is_empty())?;
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.chars().any(char::is_control) {
        return None;
    }
    if raw_ids.iter().any(|raw| !raw.is_empty() && trimmed == *raw) {
        return None;
    }
    let label: String = trimmed.chars().take(80).collect();
    let label = label.trim();
    if label.is_empty() || raw_ids.iter().any(|raw| !raw.is_empty() && label == *raw) {
        return None;
    }
    Some(label.to_owned())
}

fn safe_detail(detail: &str, kind: DiagnosticsConditionKind) -> String {
    let trimmed = detail.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
    {
        return kind.label().to_owned();
    }
    trimmed.chars().take(160).collect()
}

fn map_condition(kind: DiagnosticsConditionKind) -> CollectorCondition {
    match kind {
        DiagnosticsConditionKind::SavedHistory => CollectorCondition::SavedHistory,
        DiagnosticsConditionKind::BackfillCap => CollectorCondition::BackfillCap,
        DiagnosticsConditionKind::SourceError => CollectorCondition::SourceError,
        DiagnosticsConditionKind::DelayedCollection => CollectorCondition::DelayedCollection,
        DiagnosticsConditionKind::MetadataOnly => CollectorCondition::MetadataOnly,
        DiagnosticsConditionKind::PermissionDenied => CollectorCondition::PermissionDenied,
        DiagnosticsConditionKind::UnsupportedRevisionLinkage => {
            CollectorCondition::UnsupportedRevisionLinkage
        }
        DiagnosticsConditionKind::UnsupportedClass => CollectorCondition::UnsupportedClass,
        DiagnosticsConditionKind::CollectionLimited => CollectorCondition::CollectionLimited,
        DiagnosticsConditionKind::UnknownCoverage => CollectorCondition::UnknownCoverage,
    }
}

fn capture_class_label(class: CaptureClass) -> &'static str {
    match class {
        CaptureClass::Prompts => "Prompts",
        CaptureClass::Commands => "Commands",
        CaptureClass::Checks => "Checks",
        CaptureClass::ReportedEdits => "Reported edits",
        CaptureClass::DelegatedWorkerLinks => "Delegated worker links",
        CaptureClass::RevisionLinks => "Revision links",
    }
}

fn summary_task_title(summary: &WorkSummary) -> Option<&str> {
    let SummaryValue::Known(task) = &summary.task else {
        return None;
    };
    task.title.as_deref()
}

fn run_scope_label(
    scope: &CaptureScopeDiagnostics,
    labels: &DecisionHealthLabels,
    summaries: &[WorkSummary],
) -> String {
    let source_id = &scope.scope.source_id;
    let session_id = scope.scope.session_id.as_deref().unwrap_or("");
    let worker_id = scope.scope.worker_id.as_deref();
    let turn_id = scope.scope.turn_id.as_deref().unwrap_or("");
    let raw_ids = [
        source_id.as_str(),
        session_id,
        worker_id.unwrap_or(""),
        turn_id,
    ];
    let source_label =
        safe_display_label(labels.source_name(source_id), "Unknown runtime", &raw_ids);
    let owner = labels.owner(source_id, session_id, worker_id);
    let summary_title = summaries
        .iter()
        .find(|summary| {
            summary.scope.source_session.source_id == *source_id
                && summary.scope.source_session.session_id == session_id
                && (worker_id.is_none()
                    || summary
                        .scope
                        .turn_worker
                        .as_ref()
                        .and_then(|worker| worker.worker_id.as_deref())
                        == worker_id)
        })
        .and_then(summary_task_title);
    let task = safe_display_label(
        owner
            .and_then(|label| label.task.as_deref())
            .or(summary_title),
        "Session",
        &raw_ids,
    );
    let runtime = safe_display_label(
        owner
            .and_then(|label| label.runtime.as_deref())
            .or(Some(source_label.as_str())),
        "Unknown runtime",
        &raw_ids,
    );
    format!("{task} · {runtime}")
}

fn aggregate_freshness(
    report: &CaptureDiagnosticsReport,
    summaries: &[WorkSummary],
) -> HealthFreshness {
    let mut page_truncated = report.bounds.page_truncated;
    let mut collection_truncated = report.bounds.collection_truncated;
    let mut backfill_limited = false;
    let mut collector_delayed = false;
    let mut source_error = false;
    for scope in report.sources.iter().chain(report.runs.iter()) {
        page_truncated |= scope.freshness.page_truncated;
        collection_truncated |= scope.freshness.collection_truncated;
        backfill_limited |= scope.freshness.backfill_limited;
        collector_delayed |= scope.freshness.collection_delayed;
        source_error |= scope.freshness.source_error;
    }
    let discovery = report.bounds.discovery;
    let outside_window = discovery.map_or(0, |bounds| bounds.outside_window);
    let outside_cap = discovery.map_or(0, |bounds| bounds.outside_cap);
    let scan_partial = discovery.is_some_and(|bounds| bounds.scan_partial);
    let handles_partial = discovery.is_some_and(|bounds| bounds.handles_partial);
    backfill_limited |= outside_window > 0 || outside_cap > 0;
    let agent_coverage_incomplete = summaries.iter().any(|summary| {
        let coverage = &summary.evidence_coverage;
        coverage.state != CoverageState::Complete
            || coverage.page_truncated
            || coverage.collection_truncated
    });
    HealthFreshness {
        saved_history: true,
        page_truncated,
        collection_truncated,
        backfill_limited,
        collector_delayed,
        source_error,
        observations_loaded: report.bounds.observations_loaded,
        observations_scanned: report.bounds.observations_scanned,
        sources_reported: report.summary.sources_reported,
        sources_seen: report.summary.sources_seen,
        runs_reported: report.summary.runs_reported,
        runs_seen: report.summary.runs_seen,
        outside_window,
        outside_cap,
        scan_partial,
        handles_partial,
        sources_truncated: report.bounds.sources_truncated,
        run_scopes_truncated: report.bounds.run_scopes_truncated,
        agent_coverage_incomplete,
        retained_observations: report.bounds.retained_observations,
        receipt_sequence: report.bounds.receipt_sequence,
    }
}

fn push_collector_issue(
    issues: &mut Vec<CollectorHealthIssue>,
    truncated: &mut bool,
    condition: CollectorCondition,
    scope: String,
    affected: Vec<String>,
    detail: String,
) {
    if issues.len() >= MAX_DISPLAYED_COLLECTOR_ISSUES {
        *truncated = true;
        return;
    }
    issues.push(CollectorHealthIssue::new(
        condition, scope, affected, detail,
    ));
}

fn build_collector_issues(
    report: &CaptureDiagnosticsReport,
    labels: &DecisionHealthLabels,
    summaries: &[WorkSummary],
) -> (Vec<CollectorHealthIssue>, bool) {
    let mut issues = Vec::new();
    let mut truncated = false;
    let mut seen_source_conditions: BTreeSet<(ExtensionId, CollectorCondition)> = BTreeSet::new();
    let mut seen_run_conditions: BTreeSet<(ExtensionId, CollectorCondition, String)> =
        BTreeSet::new();

    for scope in &report.sources {
        let source_id = &scope.scope.source_id;
        let raw_ids = [source_id.as_str()];
        let source_label =
            safe_display_label(labels.source_name(source_id), "Unknown source", &raw_ids);
        for condition in &scope.conditions {
            let mapped = map_condition(condition.kind);
            seen_source_conditions.insert((source_id.clone(), mapped));
            let affected = condition
                .affected_classes
                .iter()
                .map(|class| capture_class_label(*class).to_owned())
                .collect();
            push_collector_issue(
                &mut issues,
                &mut truncated,
                mapped,
                source_label.clone(),
                affected,
                safe_detail(&condition.detail, condition.kind),
            );
        }
    }

    for scope in &report.runs {
        let source_id = &scope.scope.source_id;
        let scope_label = run_scope_label(scope, labels, summaries);
        for condition in &scope.conditions {
            let mapped = map_condition(condition.kind);
            if seen_source_conditions.contains(&(source_id.clone(), mapped)) {
                continue;
            }
            if !seen_run_conditions.insert((source_id.clone(), mapped, scope_label.clone())) {
                continue;
            }
            let affected = condition
                .affected_classes
                .iter()
                .map(|class| capture_class_label(*class).to_owned())
                .collect();
            push_collector_issue(
                &mut issues,
                &mut truncated,
                mapped,
                scope_label.clone(),
                affected,
                safe_detail(&condition.detail, condition.kind),
            );
        }
    }
    (issues, truncated)
}

fn build_agent_failures(
    summaries: &[WorkSummary],
    labels: &DecisionHealthLabels,
) -> (Vec<AgentFailureItem>, bool) {
    let mut failures = Vec::new();
    let mut truncated = false;
    for summary in summaries {
        let SummaryValue::Known(outcome) = &summary.outcome else {
            continue;
        };
        if outcome.state != OutcomeState::Failed {
            continue;
        }
        if failures.len() >= MAX_DISPLAYED_AGENT_FAILURES {
            truncated = true;
            break;
        }
        let source_id = &summary.scope.source_session.source_id;
        let session_id = summary.scope.source_session.session_id.as_str();
        let worker_id = summary
            .scope
            .turn_worker
            .as_ref()
            .and_then(|worker| worker.worker_id.as_deref());
        let turn_id = summary
            .scope
            .turn_worker
            .as_ref()
            .and_then(|worker| worker.turn_id.as_deref());
        let raw_ids = [
            source_id.as_str(),
            session_id,
            worker_id.unwrap_or(""),
            turn_id.unwrap_or(""),
        ];
        let owner = labels.owner(source_id, session_id, worker_id);
        let source_label =
            safe_display_label(labels.source_name(source_id), "Unknown runtime", &raw_ids);
        let runtime = safe_display_label(
            owner
                .and_then(|label| label.runtime.as_deref())
                .or(Some(source_label.as_str())),
            "Unknown runtime",
            &raw_ids,
        );
        let project =
            safe_optional_label(owner.and_then(|label| label.project.as_deref()), &raw_ids);
        let task = safe_optional_label(
            owner
                .and_then(|label| label.task.as_deref())
                .or_else(|| summary_task_title(summary)),
            &raw_ids,
        )
        .unwrap_or_else(|| derived_agent_task(project.as_deref(), &runtime));
        failures.push(AgentFailureItem::new(task, project, runtime));
    }
    (failures, truncated)
}

fn derived_agent_task(project: Option<&str>, runtime: &str) -> String {
    if let Some(project) = project
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.contains(['/', '\\']))
    {
        return format!("{project} run");
    }
    let runtime = runtime.trim();
    if !runtime.is_empty() && !runtime.eq_ignore_ascii_case("Unknown runtime") {
        return format!("{runtime} run");
    }
    "Recorded run".to_owned()
}

fn coverage_for(
    report: &CaptureDiagnosticsReport,
    freshness: &HealthFreshness,
    collector_issues: &[CollectorHealthIssue],
    collector_truncated: bool,
    agent_truncated: bool,
) -> HealthCoverage {
    let no_sources = report.sources.is_empty()
        && report.summary.sources_seen == 0
        && report.summary.sources_reported == 0;
    if no_sources {
        return HealthCoverage::Unknown;
    }
    let limited = freshness.is_incomplete()
        || collector_truncated
        || agent_truncated
        || !collector_issues.is_empty();
    if limited {
        HealthCoverage::Limited
    } else {
        HealthCoverage::BoundedComplete
    }
}

/// Project one bounded Home health model directly from a kernel snapshot and
/// existing ER-10 capture diagnostics input.
pub(crate) fn project_decision_health(
    snapshot: &Snapshot,
    diagnostics: &CaptureDiagnostics,
    summaries: &[WorkSummary],
    labels: &DecisionHealthLabels,
) -> DecisionHealthState {
    let report = capture_diagnostics(snapshot, diagnostics, None, &BTreeMap::new());
    project_capture_diagnostics(&report, summaries, labels)
}

/// Adapt an already-presented ER-10 capture diagnostics report into the safe
/// Home health model. Collector conditions come only from the capture report;
/// agent failures come only from recorded failed work summaries.
pub(crate) fn project_capture_diagnostics(
    report: &CaptureDiagnosticsReport,
    summaries: &[WorkSummary],
    labels: &DecisionHealthLabels,
) -> DecisionHealthState {
    let freshness = aggregate_freshness(report, summaries);
    let (collector_issues, collector_truncated) = build_collector_issues(report, labels, summaries);
    let (agent_failures, agent_truncated) = build_agent_failures(summaries, labels);
    let coverage = coverage_for(
        report,
        &freshness,
        &collector_issues,
        collector_truncated,
        agent_truncated,
    );
    DecisionHealthState::new(DecisionHealthModel {
        coverage,
        freshness,
        collector_issues,
        agent_failures,
        collector_truncated,
        agent_truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ReadSnapshot;
    use agenturm_kernel::evidence_contracts::CaptureClass;
    use agenturm_kernel::work_summary::{
        EvidenceCoverage, FactRef, OutcomeSummary, SourceSessionKey, SourceSessionSummary,
        TaskOrigin, WorkSummaryScope,
    };
    use agenturm_kernel::{ExtensionFailure, ExtensionStage};
    use agenturm_ui::decision_health::{HealthStatus, ModelOrigin, RecoveryActionKind};

    use crate::discovery::DiscoveryCoverage;
    use crate::session_evidence::capture_quality::{
        CaptureDiagnostics, CaptureSourceDiagnostics, SourceClassDiagnostic,
    };

    const CAPTURE_CLASSES: [CaptureClass; 6] = [
        CaptureClass::Prompts,
        CaptureClass::Commands,
        CaptureClass::Checks,
        CaptureClass::ReportedEdits,
        CaptureClass::DelegatedWorkerLinks,
        CaptureClass::RevisionLinks,
    ];

    fn source(value: &str) -> ExtensionId {
        ExtensionId::parse(value).expect("synthetic source id")
    }

    fn supported_all(source_id: &str) -> CaptureSourceDiagnostics {
        let mut diagnostics = CaptureSourceDiagnostics::new(source(source_id));
        for class in CAPTURE_CLASSES {
            diagnostics = diagnostics.with_class(class, SourceClassDiagnostic::supported());
        }
        diagnostics
    }

    fn fact(
        source_id: &ExtensionId,
        session_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        event_id: &str,
    ) -> FactRef {
        FactRef {
            source_id: source_id.clone(),
            session_id: Some(session_id.to_owned()),
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            operation_id: None,
            event_id: event_id.to_owned(),
            revision: 0,
            observed_at_unix_ns: Some(10),
            snapshot_id: Some(ReadSnapshot::from(7)),
        }
    }

    fn summary(
        source_id: &ExtensionId,
        session_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        task_title: Option<&str>,
        outcome: OutcomeState,
        evidence_complete: bool,
    ) -> WorkSummary {
        let outcome_fact = fact(
            source_id,
            session_id,
            worker_id,
            turn_id,
            "event-failed-raw",
        );
        WorkSummary {
            contract_version: 1,
            scope: WorkSummaryScope {
                source_session: SourceSessionKey {
                    source_id: source_id.clone(),
                    session_id: session_id.to_owned(),
                },
                turn_worker: Some(agenturm_kernel::work_summary::TurnWorkerKey {
                    worker_id: worker_id.map(str::to_owned),
                    turn_id: turn_id.map(str::to_owned),
                }),
                snapshot_id: Some(ReadSnapshot::from(7)),
            },
            task: task_title.map_or(SummaryValue::Unknown, |title| {
                SummaryValue::Known(agenturm_kernel::work_summary::WorkTask {
                    title: Some(title.to_owned()),
                    origin: TaskOrigin::RecordedSessionTitle,
                    reference: None,
                    completed: None,
                    archived: None,
                })
            }),
            source_session: SourceSessionSummary {
                recorded_state: SummaryValue::Unknown,
                relationship: SummaryValue::Unknown,
                updated_at_unix_ns: None,
            },
            turn_worker: SummaryValue::Unknown,
            latest_action: SummaryValue::Unknown,
            pending_request: SummaryValue::Unknown,
            reported_changes: SummaryValue::Unknown,
            verification: SummaryValue::Unknown,
            outcome: SummaryValue::Known(OutcomeSummary {
                state: outcome,
                reason_code: Some("PRIVATE_REASON /home/operator/secret".into()),
                fact: outcome_fact,
            }),
            usage: SummaryValue::Unknown,
            evidence_refs: Vec::new(),
            evidence_coverage: EvidenceCoverage {
                state: if evidence_complete {
                    CoverageState::Complete
                } else {
                    CoverageState::Partial
                },
                page_truncated: !evidence_complete,
                collection_truncated: false,
                retained_observations: Some(1),
                receipt_sequence: Some(1),
                snapshot_id: Some(ReadSnapshot::from(7)),
                reasons: Vec::new(),
            },
        }
    }

    fn broken_source_inputs() -> (
        Snapshot,
        CaptureDiagnostics,
        Vec<WorkSummary>,
        DecisionHealthLabels,
    ) {
        let broken = source("harness.synthetic-broken-raw");
        let agent = source("harness.synthetic-agent-raw");
        let snapshot = Snapshot {
            failures: vec![ExtensionFailure {
                extension_id: broken.clone(),
                stage: ExtensionStage::AdmissionPoll,
                message: "PRIVATE_SOURCE_FAILURE_SENTINEL /home/operator/secret".into(),
            }],
            observations_truncated: true,
            history_snapshot_id: ReadSnapshot::from(7),
            ..Default::default()
        };
        let diagnostics = CaptureDiagnostics {
            sources: vec![supported_all(broken.as_str())],
            discovery: Some(DiscoveryCoverage {
                selected: 1,
                eligible: 4,
                outside_window: 3,
                outside_cap: 1,
                ..Default::default()
            }),
            collection_truncated: true,
            retained_observations: Some(12),
            receipt_sequence: Some(4),
        };
        let summaries = vec![summary(
            &agent,
            "session-agent-raw",
            Some("worker-agent-raw"),
            Some("turn-agent-raw"),
            Some("Fix checkout retry"),
            OutcomeState::Failed,
            true,
        )];
        let mut labels = DecisionHealthLabels::new();
        labels.insert_source(broken, "Pi");
        labels.insert_source(agent.clone(), "Codex");
        labels.insert_owner(
            agent,
            "session-agent-raw",
            None,
            HealthOwnerLabel::new(
                Some("Fix checkout retry"),
                Some("payments-web"),
                Some("Codex"),
            ),
        );
        (snapshot, diagnostics, summaries, labels)
    }

    #[test]
    fn broken_source_and_failed_agent_show_both_independently_without_raw_ids() {
        let (snapshot, diagnostics, summaries, labels) = broken_source_inputs();
        let state = project_decision_health(&snapshot, &diagnostics, &summaries, &labels);
        let model = state.model();
        assert_eq!(model.coverage, HealthCoverage::Limited);
        assert!(model.freshness.saved_history);
        assert!(model.freshness.page_truncated);
        assert!(model.freshness.backfill_limited);
        assert!(model.freshness.source_error);
        assert_eq!(model.freshness.outside_window, 3);
        assert_eq!(model.freshness.outside_cap, 1);
        assert!(
            model.collector_issues.iter().any(|issue| {
                issue.condition == CollectorCondition::SourceError && issue.scope == "Pi"
            }),
            "{:?}",
            model.collector_issues
        );
        assert!(
            model
                .collector_issues
                .iter()
                .any(|issue| issue.condition == CollectorCondition::BackfillCap)
        );
        assert_eq!(model.agent_failures.len(), 1);
        assert_eq!(model.agent_failures[0].task, "Fix checkout retry");
        assert_eq!(
            model.agent_failures[0].project.as_deref(),
            Some("payments-web")
        );
        assert_eq!(model.agent_failures[0].runtime, "Codex");
        assert_eq!(
            model.recovery_action().map(|action| action.kind),
            Some(RecoveryActionKind::CheckSource)
        );

        let rendered = format!(
            "{} {} {:?}",
            model.strip_summary(),
            model.freshness.freshness_line(),
            model
        );
        let lower = rendered.to_ascii_lowercase();
        assert!(!lower.contains("all clear"), "{rendered}");
        for forbidden in [
            "harness.synthetic-broken-raw",
            "harness.synthetic-agent-raw",
            "session-agent-raw",
            "worker-agent-raw",
            "turn-agent-raw",
            "event-failed-raw",
            "PRIVATE_SOURCE_FAILURE_SENTINEL",
            "PRIVATE_REASON",
            "/home/operator/secret",
        ] {
            assert!(
                !rendered.contains(forbidden),
                "leaked {forbidden}: {rendered}"
            );
        }
    }

    #[test]
    fn collector_trouble_and_agent_failure_are_not_collapsed_into_each_other() {
        let broken = source("harness.synthetic-collector-only");
        let snapshot = Snapshot {
            failures: vec![ExtensionFailure {
                extension_id: broken.clone(),
                stage: ExtensionStage::AdmissionRead,
                message: "PRIVATE /home/operator/secret".into(),
            }],
            history_snapshot_id: ReadSnapshot::from(3),
            ..Default::default()
        };
        let diagnostics = CaptureDiagnostics {
            sources: vec![supported_all(broken.as_str()).delayed()],
            ..Default::default()
        };
        let mut labels = DecisionHealthLabels::new();
        labels.insert_source(broken, "Pi");
        let collector_only = project_decision_health(&snapshot, &diagnostics, &[], &labels);
        assert!(!collector_only.model().collector_issues.is_empty());
        assert!(collector_only.model().agent_failures.is_empty());
        assert_eq!(collector_only.model().agent_failure_count(), 0);
        assert_eq!(
            collector_only.model().status(),
            HealthStatus::NeedsAttention
        );

        let agent = source("harness.synthetic-agent-only");
        let failed = vec![summary(
            &agent,
            "session-agent-raw",
            None,
            None,
            Some("Fix checkout retry"),
            OutcomeState::Failed,
            true,
        )];
        let agent_only = project_decision_health(
            &Snapshot::default(),
            &CaptureDiagnostics::default(),
            &failed,
            &DecisionHealthLabels::default(),
        );
        assert!(agent_only.model().collector_issues.is_empty());
        assert_eq!(agent_only.model().agent_failures.len(), 1);
        assert_eq!(agent_only.model().coverage, HealthCoverage::Unknown);
        assert_eq!(agent_only.model().status(), HealthStatus::NeedsAttention);
        assert_eq!(
            agent_only
                .model()
                .recovery_action()
                .map(|action| action.kind),
            Some(RecoveryActionKind::InspectFailedTask)
        );
    }

    #[test]
    fn labels_never_fall_back_to_raw_identifiers_or_paths() {
        let broken = source("harness.synthetic-raw-source");
        let agent = source("harness.synthetic-raw-agent");
        let snapshot = Snapshot {
            failures: vec![ExtensionFailure {
                extension_id: broken.clone(),
                stage: ExtensionStage::AdmissionPoll,
                message: "PRIVATE_SENTINEL /home/operator/private/secret".into(),
            }],
            history_snapshot_id: ReadSnapshot::from(5),
            ..Default::default()
        };
        let diagnostics = CaptureDiagnostics {
            sources: vec![supported_all(broken.as_str())],
            ..Default::default()
        };
        let summaries = vec![summary(
            &agent,
            "session-raw-agent",
            Some("worker-raw-agent"),
            Some("turn-raw-agent"),
            Some("Fix checkout retry"),
            OutcomeState::Failed,
            true,
        )];
        let mut labels = DecisionHealthLabels::new();
        // A raw identifier or path supplied as a label must be rejected.
        labels.insert_source(broken, "harness.synthetic-raw-source");
        labels.insert_owner(
            agent,
            "session-raw-agent",
            Some("worker-raw-agent"),
            HealthOwnerLabel::new(
                Some("session-raw-agent"),
                Some("/home/operator/private/secret-repo"),
                Some("worker-raw-agent"),
            ),
        );
        let state = project_decision_health(&snapshot, &diagnostics, &summaries, &labels);
        let rendered = format!("{} {:?}", state.model().strip_summary(), state.model());
        for forbidden in [
            "harness.synthetic-raw-source",
            "harness.synthetic-raw-agent",
            "session-raw-agent",
            "worker-raw-agent",
            "turn-raw-agent",
            "secret-repo",
            "/home/operator/private",
            "PRIVATE_SENTINEL",
        ] {
            assert!(
                !rendered.contains(forbidden),
                "leaked {forbidden}: {rendered}"
            );
        }
        assert_eq!(state.model().collector_issues[0].scope, "Unknown source");
        assert_eq!(state.model().agent_failures[0].project, None);
        assert_eq!(state.model().agent_failures[0].task, "Recorded run");
        assert!(!state.model().agent_failures[0].task.contains("Untitled"));

        assert_eq!(
            project_display_label("/home/operator/private/payments-web"),
            Some("payments-web".into())
        );
        assert_eq!(
            project_display_label("/home/operator/private"),
            Some("private".into())
        );
        assert_eq!(project_display_label(""), None);
    }

    #[test]
    fn incomplete_summary_coverage_limits_page_and_stays_bounded() {
        let source_id = source("harness.synthetic-captured");
        let snapshot = Snapshot {
            history_snapshot_id: ReadSnapshot::from(11),
            ..Default::default()
        };
        let diagnostics = CaptureDiagnostics {
            sources: vec![supported_all(source_id.as_str())],
            ..Default::default()
        };
        let summaries = vec![summary(
            &source_id,
            "session-complete",
            None,
            None,
            Some("Completed task"),
            OutcomeState::Completed,
            false,
        )];
        let mut labels = DecisionHealthLabels::new();
        labels.insert_source(source_id.clone(), "Pi");
        let state = project_decision_health(&snapshot, &diagnostics, &summaries, &labels);
        let model = state.model();
        assert!(model.freshness.agent_coverage_incomplete);
        assert_eq!(model.coverage, HealthCoverage::Limited);
        assert_eq!(model.status(), HealthStatus::CoverageLimited);
        assert!(!model.has_attention());
        assert_eq!(
            model.recovery_action().map(|action| action.kind),
            Some(RecoveryActionKind::RefreshBoundedHistory)
        );
        let rendered = format!("{} {:?}", model.strip_summary(), model);
        assert!(!rendered.to_ascii_lowercase().contains("all clear"));
    }

    #[test]
    fn display_caps_mark_truncation_and_never_claim_coverage() {
        let agent = source("harness.synthetic-many-failures");
        let summaries: Vec<WorkSummary> = (0..=MAX_DISPLAYED_AGENT_FAILURES)
            .map(|index| {
                summary(
                    &agent,
                    &format!("session-{index}-raw"),
                    None,
                    None,
                    Some(&format!("Failed task {index}")),
                    OutcomeState::Failed,
                    true,
                )
            })
            .collect();
        let state = project_decision_health(
            &Snapshot::default(),
            &CaptureDiagnostics::default(),
            &summaries,
            &DecisionHealthLabels::default(),
        );
        let model = state.model();
        assert_eq!(model.agent_failures.len(), MAX_DISPLAYED_AGENT_FAILURES);
        assert!(model.agent_truncated);
        assert_eq!(
            model.agent_failure_count(),
            MAX_DISPLAYED_AGENT_FAILURES + 1
        );
        // No collector page was supplied, so coverage stays explicitly unknown
        // while the display cap still limits the agent-failure list.
        assert_eq!(model.coverage, HealthCoverage::Unknown);
        assert!(
            !model
                .strip_summary()
                .to_ascii_lowercase()
                .contains("all clear")
        );
    }

    #[test]
    fn projected_health_state_returns_to_original_model_origin() {
        let (snapshot, diagnostics, summaries, labels) = broken_source_inputs();
        let mut state = project_decision_health(&snapshot, &diagnostics, &summaries, &labels);
        let origin = ModelOrigin::new("Checkout review");
        assert_eq!(
            state.open_detail(origin.clone()),
            agenturm_ui::decision_health::DecisionHealthEvent::OpenDetail
        );
        assert!(state.is_detail());
        state.set_task_origin("Some other task");
        assert_eq!(
            state.close_detail(),
            agenturm_ui::decision_health::DecisionHealthEvent::ReturnToTask(origin)
        );
        assert!(!state.is_detail());
    }

    #[test]
    fn anonymous_failed_agent_uses_project_runtime_fallback_not_untitled() {
        let source_id = source("harness.synthetic-anon-source");
        let snapshot = Snapshot::default();
        let diagnostics = CaptureDiagnostics::default();
        let summaries = vec![summary(
            &source_id,
            "session-anon",
            None,
            None,
            None,
            OutcomeState::Failed,
            true,
        )];
        let mut labels = DecisionHealthLabels::new();
        labels.insert_source(source_id.clone(), "Pi");
        labels.insert_owner(
            source_id,
            "session-anon",
            None,
            HealthOwnerLabel::new(None, Some("storefront"), Some("Pi")),
        );
        let state = project_decision_health(&snapshot, &diagnostics, &summaries, &labels);
        let failure = &state.model().agent_failures[0];
        assert_eq!(failure.task, "storefront run");
        assert_eq!(failure.project.as_deref(), Some("storefront"));
        assert_eq!(failure.runtime, "Pi");
        assert!(!failure.task.contains("Untitled"));
    }
}
