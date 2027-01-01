//! Session presentation for the inspector Overview, Details and identity.
//!
//! Overview leads with the strongest recorded concern, keeps a compact intent
//! line (admitted title or project plus runtime and start) and labels reported
//! edits without claiming verified writes. Details keeps ordinary environment
//! context (project, runtime, known model, start, duration, meaningful
//! delegation and review state) and moves exact identifiers and collection
//! limits behind the explicit technical references toggle. Missing values are
//! omitted rather than rendered as "Unreported" filler.

use crate::session_evidence::decision_brief::{self, CompletionBrief};
use crate::session_evidence::summary::{
    self,
    priority::{self, PriorityKind},
};
use agenturm_kernel::work_summary::{
    CheckResult, ReportedChangesSummary, SummaryValue, VerificationStatus, WorkSummary,
};
use agenturm_kernel::{
    ExtensionId, MetricRow, Observation, ObservationKind, ObservationScope, Snapshot,
};
use agenturm_ui::{ProjectOrigin, RecordedSession};
use std::collections::{BTreeMap, BTreeSet};

/// Whether request text may be shown. Callers must establish a current grant;
/// revoked or ungranted text is never used as a title or preview.
#[allow(dead_code)] // Revoked is constructed by callers/tests when a grant is withdrawn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RequestDisclosure {
    Authorized,
    NotAuthorized,
    Revoked,
}

/// Exact owner identity plus safe display context for one run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SessionIdentity {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    /// Admitted title only; never a prompt excerpt or revoked fallback.
    pub title: Option<String>,
    /// Human project label (final path component) when a project was recorded.
    pub project: Option<String>,
    pub runtime: String,
    pub start_unix_ns: Option<u64>,
    /// Request excerpt only when explicitly authorized; never a fallback title.
    pub excerpt: Option<String>,
}

impl SessionIdentity {
    /// Exact selection key for one row; two equal-looking anonymous runs keep
    /// distinct keys.
    #[allow(dead_code)] // Used by UI route wiring and identity tests.
    pub(super) fn key(&self) -> (&str, &str, Option<&str>) {
        (
            self.source_id.as_str(),
            self.session_id.as_str(),
            self.worker_id.as_deref(),
        )
    }

    /// Short recognizable label: admitted title or project, runtime and start.
    pub(super) fn headline(&self) -> String {
        let (mut value, has_subject) = match (&self.title, &self.project) {
            (Some(title), _) => (title.clone(), true),
            (None, Some(project)) => (project.clone(), true),
            (None, None) => (format!("{} session", self.runtime), false),
        };
        if has_subject && !value.split(" · ").any(|part| part == self.runtime) {
            value.push_str(" · ");
            value.push_str(&self.runtime);
        }
        if let Some(start) = self.start_unix_ns
            && start > 0
        {
            value.push_str(" · started ");
            value.push_str(&agenturm_ui::time_format::timestamp(start));
        }
        value
    }
}

/// Build the recognizable identity for a run at this page. The exact source,
/// session and worker identity remains separate from the display label.
pub(super) fn session_identity(
    session: &RecordedSession,
    evidence: &[&Observation],
    truncated: bool,
    disclosure: RequestDisclosure,
    request_text: Option<&str>,
) -> SessionIdentity {
    let summary = summary_for(session, evidence, truncated);
    let rows = latest_rows(evidence);
    let (start, _) = session_span(session, &summary, &rows, truncated);
    SessionIdentity {
        source_id: session.harness_id.clone(),
        session_id: session.session_id.clone(),
        worker_id: session.worker_id.clone(),
        title: admitted_title(session),
        project: project_label(session),
        runtime: session.provider_label().to_owned(),
        start_unix_ns: start,
        excerpt: request_excerpt(request_text, disclosure),
    }
}

/// Return a one-line request excerpt only on explicit authorization. A
/// revoked or ungranted request never becomes a preview or fallback title.
pub(super) fn request_excerpt(text: Option<&str>, disclosure: RequestDisclosure) -> Option<String> {
    if disclosure != RequestDisclosure::Authorized {
        return None;
    }
    let raw = text?;
    let text = clean_display_line(raw);
    if text.is_empty() || is_identifier_shape(&text) {
        return None;
    }
    const LIMIT: usize = 120;
    if text.chars().count() <= LIMIT {
        return Some(text);
    }
    let mut bounded: String = text.chars().take(LIMIT - 1).collect();
    bounded.push('…');
    Some(bounded)
}

/// Overview post-processing for the shared inspector pane: replace repeated
/// or filler rows with ranked recorded concerns, compact intent and only
/// decision-relevant uncertainty.
#[cfg(test)]
pub(super) fn add_context(snapshot: &mut Snapshot, pane: &ExtensionId, session: &RecordedSession) {
    add_context_for_view(snapshot, pane, session, true);
}

/// Build Overview rows for a specific session view. The completion brief is
/// reduced only when Overview is actually shown, keeping other tabs cheap.
#[allow(dead_code)] // Used by the test helper and retained for existing callers.
pub(super) fn add_context_for_view(
    snapshot: &mut Snapshot,
    pane: &ExtensionId,
    session: &RecordedSession,
    include_brief: bool,
) {
    let _ = add_context_and_action_for_view(snapshot, pane, session, include_brief);
}

/// Same projection as [`add_context_for_view`], also returning the optional
/// contextual action bound to the selected lead's exact target. The host
/// stores this on the inspected page for the shared Enter key.
#[allow(dead_code)] // O wires this at the lib.rs Overview call site.
pub(super) fn add_context_and_action_for_view(
    snapshot: &mut Snapshot,
    pane: &ExtensionId,
    session: &RecordedSession,
    include_brief: bool,
) -> Option<decision_brief::BriefAction> {
    let (rows, action) = {
        let evidence = scoped_evidence(snapshot, session);
        let summary = summary_for(session, &evidence, snapshot.observations_truncated);
        let latest = latest_rows(&evidence);
        if include_brief
            && let Some(owner) = decision_brief::session_overview_owner(session, &evidence)
        {
            let brief = decision_brief::project_session_overview_brief(
                &evidence,
                &summary,
                &owner,
                Some(snapshot.history_snapshot_id),
                None,
                snapshot.observations_truncated,
            );
            let overview = brief.overview_for(Some(&summary));
            (overview.rows, overview.action)
        } else {
            (
                overview_rows(
                    session,
                    &summary,
                    &latest,
                    snapshot.observations_truncated,
                    None,
                ),
                None,
            )
        }
    };
    if let Some(pane) = snapshot.panes.get_mut(pane) {
        pane.rows = rows;
    }
    action
}

/// Replace Details pane rows with ordinary environment context and return the
/// exact identifiers and collection limits that remain available via `#`.
pub(super) fn summarize_details(
    snapshot: &mut Snapshot,
    pane: &ExtensionId,
    session: &RecordedSession,
) -> Option<Vec<MetricRow>> {
    let (details, references) = {
        let evidence = scoped_evidence(snapshot, session);
        let summary = summary_for(session, &evidence, snapshot.observations_truncated);
        let latest = latest_rows(&evidence);
        let details = details_rows(session, &summary, &latest, snapshot.observations_truncated);
        let references = reference_rows(
            session,
            &summary,
            &latest,
            &evidence,
            snapshot.observations_truncated,
        );
        (details, references)
    };
    let pane = snapshot.panes.get_mut(pane)?;
    pane.rows = details;
    Some(references)
}

fn summary_for(
    session: &RecordedSession,
    evidence: &[&Observation],
    truncated: bool,
) -> WorkSummary {
    summary::project_session_summary(session, evidence, None, truncated)
}

fn scoped_evidence<'a>(snapshot: &'a Snapshot, session: &RecordedSession) -> Vec<&'a Observation> {
    snapshot
        .observations
        .iter()
        .filter(|row| {
            row.harness_id.as_str() == session.harness_id
                && row.identity.scope == ObservationScope::Session
                && row.identity.session_id.as_deref() == Some(session.session_id.as_str())
                && session
                    .worker_id
                    .as_ref()
                    .is_none_or(|worker| row.identity.worker_id.as_ref() == Some(worker))
        })
        .collect()
}

/// Latest revision per exact event, in recorded chronological order. This is
/// only for presentation counts; summary projection performs its own exact
/// normalization.
fn latest_rows<'a>(evidence: &[&'a Observation]) -> Vec<&'a Observation> {
    let mut latest: BTreeMap<(&str, &str), &'a Observation> = BTreeMap::new();
    for &row in evidence {
        let slot = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > slot.revision {
            *slot = row;
        }
    }
    let mut rows: Vec<&Observation> = latest.into_values().collect();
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

fn overview_rows(
    session: &RecordedSession,
    summary: &WorkSummary,
    rows: &[&Observation],
    truncated: bool,
    brief: Option<&CompletionBrief>,
) -> Vec<MetricRow> {
    if let Some(brief) = brief {
        // One lead and its strongest supported next action; the session header
        // already carries identity, so no duplicate intent, unknown edit detail
        // or page bookkeeping is repeated here.
        return brief.overview_for(Some(summary)).rows;
    }
    let mut output = Vec::new();
    let leads = priority::rank(summary);
    for lead in &leads {
        output.push(MetricRow {
            label: lead.kind.label().into(),
            value: lead.row_value(),
        });
    }

    // Intent keeps one recognizable line even when the title is anonymous:
    // admitted title or project, runtime and recorded start.
    let identity = session_identity(
        session,
        rows,
        truncated,
        RequestDisclosure::NotAuthorized,
        None,
    );
    output.push(MetricRow {
        label: "Intent".into(),
        value: identity.headline(),
    });

    // Conditional: latest meaningful step while an operation is active. Do
    // not repeat an identical lead or fill a quiet run.
    if leads
        .iter()
        .any(|lead| lead.kind == PriorityKind::ActiveOperation)
        && let Some(activity) = native_last_activity(session)
        && !output.iter().any(|row| row.value.contains(&activity))
    {
        output.push(MetricRow {
            label: "Latest step".into(),
            value: activity,
        });
    }

    if let Some(changes) = summary.reported_changes.known() {
        output.push(MetricRow {
            label: "Reported edits".into(),
            value: reported_changes_overview(changes),
        });
    }

    // Show current passing verification only where no ranked lead already
    // carries it. Failed/stale checks and completed-outcome verification are
    // already in the lead rows.
    if let Some(verification) = summary.verification.known()
        && verification.status == VerificationStatus::Passed
        && !leads.iter().any(|lead| {
            matches!(
                lead.kind,
                PriorityKind::Outcome | PriorityKind::StaleCheck | PriorityKind::OpenFailure
            )
        })
    {
        let categories =
            categories_with_result(verification, |result| result == CheckResult::Passed);
        let value = if categories.is_empty() {
            "Passed".to_owned()
        } else {
            format!("Passed · {}", categories.join(", "))
        };
        output.push(MetricRow {
            label: "Checks".into(),
            value,
        });
    }

    if let Some(coverage) = coverage_note(session, summary, truncated) {
        output.push(MetricRow {
            label: "Coverage".into(),
            value: coverage,
        });
    }
    output
}

fn coverage_note(
    session: &RecordedSession,
    summary: &WorkSummary,
    truncated: bool,
) -> Option<String> {
    let mut parts = Vec::new();
    if !session.pending_status_known {
        parts.push("pending requests may be missing");
    }
    if truncated
        && (summary.outcome.known().is_none()
            || summary.verification.known().is_none()
            || !session.pending_status_known)
    {
        parts.push("earlier activity not loaded");
    }
    if summary.evidence_coverage.collection_truncated {
        parts.push("retained records are incomplete");
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn reported_changes_overview(changes: &ReportedChangesSummary) -> String {
    let mut parts = Vec::new();
    let present = |value: &SummaryValue<u64>| {
        matches!(value, SummaryValue::Known(_) | SummaryValue::Partial(_))
    };
    if [
        &changes.added,
        &changes.updated,
        &changes.deleted,
        &changes.moved,
    ]
    .into_iter()
    .any(present)
    {
        parts.push(format!(
            "reported edit · added {} · updated {} · deleted {} · moved {}",
            count_text(&changes.added),
            count_text(&changes.updated),
            count_text(&changes.deleted),
            count_text(&changes.moved),
        ));
    }
    if present(&changes.reported_targets) {
        let targets = count_text(&changes.reported_targets);
        let singular = matches!(
            &changes.reported_targets,
            SummaryValue::Known(1) | SummaryValue::Partial(1)
        );
        parts.push(format!(
            "{targets} reported target{}",
            if singular { "" } else { "s" }
        ));
    }
    if parts.is_empty() {
        if changes.records.is_empty() {
            return "file changes reported · details unknown".into();
        }
        parts.push("reported change · target and edit details unknown".into());
    }
    parts.push("write unverified".into());
    parts.join(" · ")
}

fn categories_with_result(
    verification: &agenturm_kernel::work_summary::VerificationSummary,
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

fn count_text(value: &SummaryValue<u64>) -> String {
    match value {
        SummaryValue::Known(value) => value.to_string(),
        SummaryValue::Partial(value) => format!("at least {value}"),
        _ => "unknown".into(),
    }
}

fn details_rows(
    session: &RecordedSession,
    summary: &WorkSummary,
    rows: &[&Observation],
    truncated: bool,
) -> Vec<MetricRow> {
    let mut output = Vec::new();
    let mut add = |label: &str, value: &str| {
        let value = value.trim();
        if !value.is_empty() {
            output.push(MetricRow {
                label: label.into(),
                value: value.into(),
            });
        }
    };

    if session.project_origin.is_some()
        && let Some(path) = session
            .project_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
    {
        add("Project", path);
    }
    let runtime = session.provider_label();
    if !runtime.trim().is_empty() {
        add("Runtime", runtime);
    }
    if let Some(context) = &session.native_context {
        if let Some(model) = context
            .model_provider
            .as_deref()
            .map(clean_display_line)
            .filter(|value| !value.is_empty())
        {
            add("Model", &model);
        }
        let worker_label = agent_context_label(context);
        if let Some(label) = worker_label {
            if session.worker_id.is_some() {
                add("Worker", &label);
            } else {
                add("Agent", &label);
            }
        }
    }

    let (start, end) = session_span(session, summary, rows, truncated);
    if let Some(start) = start {
        add("Start", &agenturm_ui::time_format::timestamp(start));
    }
    if let (Some(start), Some(end)) = (start, end)
        && end >= start
        && end > 0
    {
        let duration = duration_text(end - start);
        let ongoing = matches!(
            summary.outcome.known().map(|outcome| outcome.state),
            Some(
                agenturm_kernel::work_summary::OutcomeState::Running
                    | agenturm_kernel::work_summary::OutcomeState::Paused
            )
        ) || matches!(session.state.as_deref(), Some("running" | "paused"));
        add(
            "Duration",
            &if ongoing {
                format!("{duration} so far")
            } else {
                duration
            },
        );
    }

    if let Some(parent) = parent_delegation(session) {
        add("Parent", &parent);
    }
    let children = declared_child_workers(rows);
    if !children.is_empty() {
        let plural = if children.len() == 1 { "" } else { "s" };
        let scope = if truncated { " on this page" } else { "" };
        add(
            "Delegation",
            &format!("{} child worker{plural} declared{scope}", children.len()),
        );
    }
    if session.review_status_known {
        add(
            "Review",
            if session.reviewed {
                "Reviewed"
            } else {
                "Not reviewed"
            },
        );
    }
    output
}

fn reference_rows(
    session: &RecordedSession,
    summary: &WorkSummary,
    rows: &[&Observation],
    evidence: &[&Observation],
    truncated: bool,
) -> Vec<MetricRow> {
    let mut output = Vec::new();
    let mut add = |label: &str, value: &str| {
        let value = value.trim();
        if !value.is_empty() {
            output.push(MetricRow {
                label: label.into(),
                value: value.into(),
            });
        }
    };
    add("Source", &session.harness_id);
    add("Session", &session.session_id);
    if let Some(worker) = session.worker_id.as_deref() {
        add("Worker", worker);
    }
    if let Some(parent) = session.parent_session_id.as_deref() {
        add("Parent session", parent);
    }
    if let Some(kind) = session.relationship_kind {
        add("Relationship", kind.as_str());
    }
    if let Some(turn) = session.turn_id.as_deref() {
        add("Turn", turn);
    }
    let turns: Vec<&str> = rows
        .iter()
        .filter_map(|row| row.identity.turn_id.as_deref())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if let Some(range) = turn_range(&turns) {
        add("Turn range", &range);
    }
    if session.updated_at_unix_ns > 0 {
        add(
            "Exact update",
            &agenturm_ui::time_format::timestamp(session.updated_at_unix_ns),
        );
    }
    if let Some(latest) = rows
        .iter()
        .map(|row| row.observed_at_unix_ns)
        .filter(|at| *at > 0)
        .max()
    {
        add(
            "Latest observation",
            &agenturm_ui::time_format::timestamp(latest),
        );
    }
    let loaded = format!(
        "{} loaded{}",
        evidence.len(),
        if truncated {
            " · earlier observations available"
        } else {
            ""
        }
    );
    add("Loaded observations", &loaded);
    if summary.evidence_coverage.collection_truncated {
        add("Collection limit", "retained records are incomplete");
    }
    if !session.pending_status_known {
        add(
            "Pending status",
            "unknown · request history may be incomplete",
        );
    }
    add("Snapshot", &session.snapshot_id.to_string());
    if let Some(identity) = session.history_identity.as_deref() {
        add("History identity", identity);
    }
    let children: Vec<&str> = declared_child_workers(rows).into_iter().collect();
    if !children.is_empty() {
        add("Child workers", &children.join(", "));
    }
    add(
        "Review receipt",
        &format!(
            "sequence {} · {} retained observations",
            session.review_version.receipt_sequence, session.review_version.retained_observations
        ),
    );
    if let Some(context) = &session.native_context
        && let Some(path) = context
            .agent_path
            .as_deref()
            .map(clean_display_line)
            .filter(|value| !value.is_empty())
    {
        add("Agent path", &path);
    }
    if session.project_origin.is_some()
        && session
            .project_path
            .as_deref()
            .is_some_and(|path| !path.trim().is_empty())
    {
        add(
            "Project source",
            match session.project_origin {
                Some(ProjectOrigin::OperatorTaskWorkspace) => "Operator task workspace",
                Some(ProjectOrigin::NativeRecordedWorkspace) => "Native session workspace",
                None => "",
            },
        );
    }
    if !session.pending_requests.is_empty() {
        let unseen = session
            .pending_requests
            .iter()
            .filter(|request| !request.seen)
            .count();
        add(
            "Pending requests",
            &format!(
                "{} recorded · {unseen} unseen",
                session.pending_requests.len()
            ),
        );
    }
    output
}

fn turn_range(turns: &[&str]) -> Option<String> {
    match turns {
        [] => None,
        [only] => Some((*only).to_owned()),
        [first, .., last] => Some(format!("{first} … {last} · {} turns", turns.len())),
    }
}

fn session_span(
    session: &RecordedSession,
    summary: &WorkSummary,
    rows: &[&Observation],
    truncated: bool,
) -> (Option<u64>, Option<u64>) {
    let explicit_start = rows
        .iter()
        .filter(|row| matches!(row.kind, ObservationKind::SessionStarted))
        .map(|row| row.observed_at_unix_ns)
        .filter(|at| *at > 0)
        .min();
    let earliest = rows
        .iter()
        .map(|row| row.observed_at_unix_ns)
        .filter(|at| *at > 0)
        .min();
    // Earlier observations omitted by a truncated page cannot prove the first
    // recorded start, so only an explicit start or a complete page supplies it.
    let start = explicit_start.or_else(|| (!truncated).then_some(earliest).flatten());
    let outcome_at = summary
        .outcome
        .known()
        .and_then(|outcome| outcome.fact.observed_at_unix_ns);
    let latest = rows
        .iter()
        .map(|row| row.observed_at_unix_ns)
        .filter(|at| *at > 0)
        .max();
    let end = outcome_at
        .or(latest)
        .or_else(|| (session.updated_at_unix_ns > 0).then_some(session.updated_at_unix_ns));
    (start, end)
}

fn duration_text(nanos: u64) -> String {
    let seconds = nanos / 1_000_000_000;
    if seconds < 60 {
        if seconds == 0 && nanos > 0 {
            "<1s".into()
        } else {
            format!("{seconds}s")
        }
    } else if seconds < 3_600 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {}m", seconds / 3_600, (seconds % 3_600) / 60)
    }
}

fn parent_delegation(session: &RecordedSession) -> Option<String> {
    let parent = session
        .parent_session_id
        .as_deref()
        .filter(|parent| !parent.trim().is_empty());
    let kind = session.relationship_kind;
    match (parent, kind) {
        (Some(_), Some(kind)) => Some(format!("{} parent", relationship_label(kind))),
        (Some(_), None) => Some("Recorded parent".into()),
        (None, Some(kind)) => Some(relationship_label(kind).into()),
        (None, None) => None,
    }
}

fn relationship_label(kind: agenturm_kernel::RelationshipKind) -> &'static str {
    match kind {
        agenturm_kernel::RelationshipKind::Delegated => "Delegated",
        agenturm_kernel::RelationshipKind::Forked => "Forked",
    }
}

fn declared_child_workers<'a>(rows: &'a [&'a Observation]) -> BTreeSet<&'a str> {
    rows.iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::WorkerSpawn(spawn) => Some(spawn.child_worker_id.as_str()),
            ObservationKind::WorkerLaunch(launch) => Some(launch.child_worker_id.as_str()),
            _ => None,
        })
        .collect()
}

fn agent_context_label(context: &agenturm_ui::NativeSessionContext) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(name) = context
        .agent_name
        .as_deref()
        .map(clean_display_line)
        .filter(|value| !value.is_empty())
    {
        parts.push(name);
    }
    if let Some(role) = context
        .agent_role
        .as_deref()
        .map(clean_display_line)
        .filter(|value| !value.is_empty())
        && !parts.iter().any(|part| part.eq_ignore_ascii_case(&role))
    {
        parts.push(role);
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn native_last_activity(session: &RecordedSession) -> Option<String> {
    let activity = session
        .native_context
        .as_deref()
        .and_then(|context| context.last_activity.as_deref())?;
    let activity = clean_display_line(activity);
    (!activity.is_empty()).then_some(activity)
}

fn admitted_title(session: &RecordedSession) -> Option<String> {
    let raw = session.task_title.as_deref()?;
    let title = clean_display_line(raw);
    if title.is_empty() || is_identifier_shape(&title) {
        return None;
    }
    if title.eq_ignore_ascii_case("untitled task") || title.eq_ignore_ascii_case("unnamed task") {
        return None;
    }
    Some(title)
}

fn project_label(session: &RecordedSession) -> Option<String> {
    session.project_origin?;
    let path = session
        .project_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())?;
    let label = std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(path);
    let label = clean_display_line(label);
    (!label.is_empty()).then_some(label)
}

fn clean_display_line(text: &str) -> String {
    let filtered: String = text
        .chars()
        .filter(|ch| !ch.is_control() && !is_bidi(*ch))
        .collect();
    filtered.split_whitespace().collect::<Vec<_>>().join(" ")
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

fn is_identifier_shape(text: &str) -> bool {
    let uuid = text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    let hex = matches!(text.len(), 32 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    uuid || hex
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
    use agenturm_kernel::{
        ExtensionId, FileChange, FileEdit, Observation, ObservationIdentity, ReadSnapshot,
        RelationshipKind, WorkerSpawn,
    };
    use agenturm_ui::{
        HomeEvidence, NativeSessionContext, RecordedSession, RequestEntry, RequestProof,
        ReviewVersion, WorkAnchor,
    };

    const SOURCE: &str = "harness.synthetic-display";
    const SESSION: &str = "display-session";
    const WORKER: &str = "display-worker";
    const TURN: &str = "display-turn";

    fn session() -> RecordedSession {
        RecordedSession {
            harness_id: SOURCE.into(),
            provider_display_name: None,
            session_id: SESSION.into(),
            worker_id: None,
            task_title: None,
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 0,
            snapshot_id: ReadSnapshot::from(7),
            state: None,
            reason: None,
            turn_id: Some(TURN.into()),
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: ReviewVersion {
                receipt_sequence: 4,
                retained_observations: 2,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        }
    }

    fn observation(event_id: &str, at: u64, kind: ObservationKind) -> Observation {
        let mut identity = ObservationIdentity::session(SESSION);
        identity.worker_id = None;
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

    fn snapshot_with(rows: Vec<Observation>) -> Snapshot {
        Snapshot {
            observations: rows,
            ..Snapshot::default()
        }
    }

    fn pane(snapshot: &mut Snapshot, id: &str, rows: Vec<MetricRow>) -> ExtensionId {
        let id = ExtensionId::parse(id).unwrap();
        snapshot.panes.insert(
            id.clone(),
            agenturm_kernel::PaneModel {
                title: "Pane".into(),
                rows,
            },
        );
        id
    }

    fn row_value<'a>(rows: &'a [MetricRow], label: &str) -> Option<&'a str> {
        rows.iter()
            .find(|row| row.label == label)
            .map(|row| row.value.as_str())
    }

    fn request_entry(event_id: &str, at: u64) -> RequestEntry {
        RequestEntry {
            owner: WorkAnchor {
                source: SOURCE.into(),
                session: SESSION.into(),
                worker: None,
                turn: Some(TURN.into()),
            },
            event_id: event_id.into(),
            revision: 0,
            timestamp: at,
            reason: "recorded".into(),
            kind: Some(NativeRequestKind::Approval),
            command: None,
            seen: false,
            proof: RequestProof {
                snapshot_id: ReadSnapshot::from(7),
                history_identity: None,
            },
        }
    }

    #[test]
    fn session_display_details_show_known_context_and_move_limits_to_references() {
        let mut session = session();
        session.task_title = Some("Checkout review".into());
        session.project_path = Some("/work/payments-api".into());
        session.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        session.worker_id = Some(WORKER.into());
        session.native_context = Some(Box::new(NativeSessionContext {
            model_provider: Some("provider-model-1".into()),
            agent_name: Some("Helper".into()),
            agent_role: Some("reviewer".into()),
            agent_path: Some("/native/agent/helper.json".into()),
            last_activity: Some("Reported change · 1 file".into()),
            recent_permission: None,
        }));
        session.parent_session_id = Some("parent-session-id".into());
        session.relationship_kind = Some(RelationshipKind::Delegated);
        session.reviewed = true;
        session.updated_at_unix_ns = 50_000_000_000;
        session.history_identity = Some("history-identity-9".into());

        let mut rows = vec![
            observation("start", 10_000_000_000, ObservationKind::SessionStarted),
            observation(
                "edit",
                20_000_000_000,
                ObservationKind::FileEdit(FileEdit {
                    updated: 1,
                    ..FileEdit::default()
                }),
            ),
            observation(
                "check",
                25_000_000_000,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            observation(
                "end",
                40_000_000_000,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ];
        rows.push(observation(
            "spawn",
            30_000_000_000,
            ObservationKind::WorkerSpawn(WorkerSpawn {
                child_worker_id: "child-a".into(),
            }),
        ));
        for row in &mut rows {
            row.identity.worker_id = Some(WORKER.into());
        }
        let mut snapshot = snapshot_with(rows);
        let overview = pane(
            &mut snapshot,
            "pane.overview",
            vec![MetricRow {
                label: "Open".into(),
                value: "dead".into(),
            }],
        );
        let details = pane(
            &mut snapshot,
            "pane.details",
            vec![MetricRow {
                label: "Scope".into(),
                value: "Selected session".into(),
            }],
        );
        add_context(&mut snapshot, &overview, &session);
        let references = summarize_details(&mut snapshot, &details, &session).unwrap();
        let detail_rows = &snapshot.panes[&details].rows;

        assert_eq!(
            row_value(detail_rows, "Project"),
            Some("/work/payments-api")
        );
        assert_eq!(row_value(detail_rows, "Runtime"), Some("Agent"));
        assert_eq!(row_value(detail_rows, "Model"), Some("provider-model-1"));
        assert_eq!(row_value(detail_rows, "Worker"), Some("Helper · reviewer"));
        assert_eq!(row_value(detail_rows, "Parent"), Some("Delegated parent"));
        assert_eq!(
            row_value(detail_rows, "Delegation"),
            Some("1 child worker declared")
        );
        assert_eq!(row_value(detail_rows, "Review"), Some("Reviewed"));
        assert!(
            row_value(detail_rows, "Start")
                .unwrap()
                .contains("1970-01-01")
        );
        assert_eq!(row_value(detail_rows, "Duration"), Some("30s"));
        for removed in [
            "Scope",
            "Updated",
            "History",
            "Turns on page",
            "Recorded state",
            "Last recorded activity",
            "Native context",
            "Parent session",
            "Snapshot",
        ] {
            assert!(
                row_value(detail_rows, removed).is_none(),
                "{removed} must not be an ordinary Details row: {detail_rows:?}"
            );
        }
        for row in detail_rows {
            assert!(!row.value.trim().is_empty(), "empty row {row:?}");
            for filler in ["Unreported", "No recorded parent", "No relationship"] {
                assert!(
                    !row.value.contains(filler),
                    "{filler} filler leaked in {row:?}"
                );
            }
        }

        assert_eq!(row_value(&references, "Source"), Some(SOURCE));
        assert_eq!(row_value(&references, "Session"), Some(SESSION));
        assert_eq!(row_value(&references, "Worker"), Some(WORKER));
        assert_eq!(
            row_value(&references, "Parent session"),
            Some("parent-session-id")
        );
        assert_eq!(row_value(&references, "Relationship"), Some("delegated"));
        assert!(row_value(&references, "Loaded observations").is_some());
        assert!(row_value(&references, "Exact update").is_some());
        assert!(row_value(&references, "Turn range").is_some());
        assert!(row_value(&references, "Snapshot").is_some());
        assert_eq!(
            row_value(&references, "History identity"),
            Some("history-identity-9")
        );
        assert_eq!(
            row_value(&references, "Agent path"),
            Some("/native/agent/helper.json")
        );
        assert_eq!(row_value(&references, "Child workers"), Some("child-a"));
        for row in &references {
            assert!(!row.value.contains("Unreported"), "{row:?}");
        }
        assert!(
            references
                .iter()
                .any(|row| row.label == "Loaded observations" && row.value.contains("5 loaded")),
            "{references:?}"
        );
    }

    #[test]
    fn session_display_details_omit_missing_and_unknown_rows() {
        let mut session = session();
        session.review_status_known = false;
        let mut snapshot = snapshot_with(Vec::new());
        let details = pane(&mut snapshot, "pane.details", Vec::new());
        let references = summarize_details(&mut snapshot, &details, &session).unwrap();
        let rows = &snapshot.panes[&details].rows;
        assert_eq!(rows.len(), 1, "only runtime is known: {rows:?}");
        assert_eq!(rows[0].label, "Runtime");
        assert_eq!(rows[0].value, "Agent");
        for absent in [
            "Project",
            "Model",
            "Worker",
            "Agent",
            "Start",
            "Duration",
            "Parent",
            "Delegation",
            "Review",
        ] {
            assert!(row_value(rows, absent).is_none(), "{rows:?}");
        }
        // Unknown review state is omitted; it is not rendered as "Unknown".
        assert!(rows.iter().all(|row| !row.value.contains("Unknown")));
        assert!(row_value(&references, "Worker").is_none());
        assert!(row_value(&references, "Parent session").is_none());
        assert!(row_value(&references, "History identity").is_none());
        assert!(row_value(&references, "Turn").is_some());
        assert!(row_value(&references, "Latest observation").is_none());
        assert!(row_value(&references, "Exact update").is_none());
        assert_eq!(
            row_value(&references, "Loaded observations"),
            Some("0 loaded")
        );
    }

    #[test]
    fn session_display_truncated_page_keeps_start_unknown_and_notes_collection_limit() {
        let mut session = session();
        session.updated_at_unix_ns = 30_000_000_000;
        session.project_path = Some("/work/alpha".into());
        session.project_origin = Some(ProjectOrigin::OperatorTaskWorkspace);
        let mut snapshot = snapshot_with(vec![
            observation(
                "check",
                10_000_000_000,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            observation(
                "end",
                20_000_000_000,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ]);
        snapshot.observations_truncated = true;
        let details = pane(&mut snapshot, "pane.details", Vec::new());
        let references = summarize_details(&mut snapshot, &details, &session).unwrap();
        let rows = &snapshot.panes[&details].rows;
        assert!(
            row_value(rows, "Start").is_none(),
            "truncated page cannot prove the session start: {rows:?}"
        );
        assert!(row_value(rows, "Duration").is_none());
        assert!(
            row_value(&references, "Loaded observations")
                .unwrap()
                .contains("earlier observations available"),
            "{references:?}"
        );
    }

    fn assert_compact_overview(rows: &[MetricRow]) {
        assert!(
            rows.len() == 2 || rows.len() == 3,
            "Overview must show one lead, one next action and at most one action: {rows:?}"
        );
        assert_eq!(rows[1].label, "Next action");
        if rows.len() == 3 {
            assert_eq!(rows[2].label, "Action");
            assert_eq!(rows[2].value, "Enter · Open exact evidence");
        }
        for removed in [
            "Outstanding risk",
            "Recorded checks",
            "Relevant checks",
            "Recovery",
            "Freshness",
            "Next inspection",
            "Intent",
            "Reported edits",
            "Latest step",
            "Coverage",
            "Open",
        ] {
            assert!(
                row_value(rows, removed).is_none(),
                "{removed} must not return as fixed Overview filler: {rows:?}"
            );
        }
        for row in rows {
            let value = row.value.to_ascii_lowercase();
            for boilerplate in [
                "freshness",
                "standalone recovery",
                "details unknown",
                "unrecorded work is unknown",
                "none recorded",
                "missing facts",
            ] {
                assert!(
                    !value.contains(boilerplate),
                    "{boilerplate} boilerplate leaked in {row:?}"
                );
            }
        }
    }

    #[test]
    fn session_display_overview_leads_with_ranked_concern_and_compact_intent() {
        let mut session = session();
        session.task_title = Some("Checkout review".into());
        session.project_path = Some("/work/payments-api".into());
        session.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        session.updated_at_unix_ns = 30_000_000_000;
        session.pending_requests.push(request_entry("wait", 5));
        let mut snapshot = snapshot_with(vec![
            observation("start", 1_000_000_000, ObservationKind::SessionStarted),
            observation(
                "wait",
                5_000_000_000,
                ObservationKind::NativeRequest(NativeRequest {
                    request_id: "request-id".into(),
                    request_kind: NativeRequestKind::Approval,
                    state: NativeRequestState::Requested,
                }),
            ),
            observation(
                "edit",
                10_000_000_000,
                ObservationKind::FileEdit(FileEdit {
                    added: 2,
                    ..FileEdit::default()
                }),
            ),
            observation(
                "shell",
                20_000_000_000,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "started".into(),
                    operation: None,
                },
            ),
        ]);
        let overview = pane(
            &mut snapshot,
            "pane.overview",
            vec![
                MetricRow {
                    label: "Open".into(),
                    value: "s Work log".into(),
                },
                MetricRow {
                    label: "Coverage".into(),
                    value: "Partial · earlier observations omitted · unrecorded work is unknown"
                        .into(),
                },
            ],
        );
        snapshot.history_snapshot_id = session.snapshot_id;
        let action = add_context_and_action_for_view(&mut snapshot, &overview, &session, true)
            .expect("waiting action");
        let rows = &snapshot.panes[&overview].rows;
        assert_compact_overview(rows);
        assert_eq!(rows[0].label, "Waiting");
        assert_eq!(
            rows[0].value,
            "Approval requested · unseen · waiting for your decision"
        );
        assert_eq!(rows[1].value, "Respond to the pending request.");
        assert_eq!(rows[2].value, "Enter · Open exact evidence");
        assert_eq!(action.target.kind, decision_brief::BriefTargetKind::Request);
        assert_eq!(action.target.source_id, SOURCE);
        assert_eq!(action.target.session_id, SESSION);
        assert_eq!(action.target.snapshot_id, Some(session.snapshot_id));
        assert_eq!(
            action.locality,
            decision_brief::BriefActionLocality::PrivateLocal
        );
        assert!(
            rows.iter()
                .all(|row| !row.value.contains("Checkout review")),
            "{rows:?}"
        );
    }

    #[test]
    fn session_display_overview_completed_without_checks_is_unconfirmed() {
        let mut session = session();
        session.project_path = Some("/work/alpha".into());
        session.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let snapshot_rows = vec![
            observation(
                "edit",
                10_000_000_000,
                ObservationKind::FileEdit(FileEdit {
                    added: 1,
                    ..FileEdit::default()
                }),
            ),
            observation(
                "complete",
                20_000_000_000,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ];
        let mut snapshot = snapshot_with(snapshot_rows);
        let overview = pane(&mut snapshot, "pane.overview", Vec::new());
        add_context(&mut snapshot, &overview, &session);
        let rows = &snapshot.panes[&overview].rows;
        assert_compact_overview(rows);
        assert_eq!(rows[0].label, "Outcome");
        assert_eq!(rows[0].value, "Completed · no recorded check.");
        assert!(
            rows[1].value.contains("Record an applicable check"),
            "{:?}",
            rows[1]
        );
        assert!(row_value(rows, "Outcome").is_some());
        assert!(row_value(rows, "Checks").is_none());
    }

    #[test]
    fn session_display_overview_combines_session_checks_with_selected_turn_and_restores_identity() {
        let mut session = session();
        session.turn_id = None;
        session.task_title = Some("Checkout review".into());
        let lifecycle = observation(
            "turn-lifecycle",
            10_000_000_000,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        );
        let mut passed = observation(
            "check-passed",
            30_000_000_000,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        );
        passed.identity.turn_id = None;
        let change = observation(
            "reported-change",
            40_000_000_000,
            ObservationKind::FileChange(FileChange {
                files: 1,
                digest: "c".repeat(64),
            }),
        );
        let mut snapshot = snapshot_with(vec![lifecycle, passed, change]);
        snapshot.history_snapshot_id = ReadSnapshot::from(7);
        let overview = pane(&mut snapshot, "pane.overview", Vec::new());
        add_context(&mut snapshot, &overview, &session);
        let rows = &snapshot.panes[&overview].rows;
        assert_compact_overview(rows);
        assert_eq!(rows[0].label, "Stale checks");
        assert_eq!(
            rows[0].value,
            "Check 'test' passed before a later recorded change; the pass does not cover it."
        );
        assert_eq!(
            rows[1].value,
            "Re-run check 'test' after the latest change."
        );
        assert!(
            rows.iter().all(|row| !row.value.contains("check-failed")
                && !row.value.contains(TURN)
                && !row.value.contains(SESSION)),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .all(|row| !row.value.to_ascii_lowercase().contains("verified")),
            "{rows:?}"
        );

        let evidence: Vec<&Observation> = snapshot.observations.iter().collect();
        let owner = decision_brief::session_overview_owner(&session, &evidence).unwrap();
        let work = summary_for(&session, &evidence, false);
        let brief = decision_brief::project_session_overview_brief(
            &evidence,
            &work,
            &owner,
            Some(ReadSnapshot::from(7)),
            None,
            false,
        );
        assert!(
            brief
                .checks
                .iter()
                .all(|check| check.fact.turn_id.is_none())
        );
        assert_eq!(
            brief
                .lifecycle
                .fact
                .as_ref()
                .and_then(|fact| fact.turn_id.as_deref()),
            Some(TURN)
        );
        assert_eq!(
            brief
                .latest_change
                .as_ref()
                .and_then(|change| change.fact.turn_id.as_deref()),
            Some(TURN)
        );
    }

    #[test]
    fn session_display_overview_keeps_quiet_running_run_calm() {
        let mut session = session();
        session.state = Some("running".into());
        session.project_path = Some("/work/alpha".into());
        session.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let mut snapshot = snapshot_with(vec![observation(
            "running",
            10_000_000_000,
            ObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: None,
            },
        )]);
        let overview = pane(&mut snapshot, "pane.overview", Vec::new());
        add_context(&mut snapshot, &overview, &session);
        let rows = &snapshot.panes[&overview].rows;
        assert_compact_overview(rows);
        assert_eq!(rows[0].label, "Current work");
        assert_eq!(rows[0].value, "Running · no current operation recorded.");
        let value = &rows[0].value;
        assert!(!value.contains("Failed") && !value.contains("Interrupted"));
        assert_eq!(
            rows[1].value,
            "Wait for the run to finish or follow it in Activity."
        );
        assert_eq!(session.state.as_deref(), Some("running"));
    }

    #[test]
    fn session_display_overview_completed_run_with_history_keeps_completed_header_and_one_lead() {
        let mut session = session();
        session.task_title = Some("Delegated review".into());
        session.project_path = Some("/work/payments-api".into());
        session.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        session.state = Some("completed".into());
        session.parent_session_id = Some("parent-session".into());
        session.relationship_kind = Some(RelationshipKind::Delegated);
        let mut snapshot = snapshot_with(vec![
            observation(
                "failed-attempt",
                10_000_000_000,
                ObservationKind::Tool {
                    category: "other".into(),
                    result: "failed".into(),
                    operation: None,
                },
            ),
            observation(
                "edit-report",
                15_000_000_000,
                ObservationKind::FileEdit(FileEdit::default()),
            ),
            observation(
                "completed-review",
                20_000_000_000,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ]);
        snapshot.observations_truncated = true;
        snapshot.history_snapshot_id = ReadSnapshot::from(7);
        let overview = pane(&mut snapshot, "pane.overview", Vec::new());
        let action =
            add_context_and_action_for_view(&mut snapshot, &overview, &session, true).unwrap();
        let rows = &snapshot.panes[&overview].rows;
        assert_compact_overview(rows);
        assert_eq!(rows[0].label, "Failed operation");
        assert_eq!(
            rows[0].value,
            "An earlier operation failed. Recovery unknown."
        );
        assert_eq!(rows[1].value, "Inspect the failed operation and its cause.");
        assert_eq!(rows[2].value, "Enter · Open exact evidence");
        assert_eq!(action.key, "Enter");
        assert_eq!(action.target.source_id, SOURCE);
        assert_eq!(action.target.session_id, SESSION);
        assert_eq!(action.target.worker_id, None);
        assert_eq!(action.target.turn_id.as_deref(), Some(TURN));
        assert_eq!(action.target.event_id, "failed-attempt");
        assert_eq!(action.target.revision, 0);
        assert_eq!(action.target.snapshot_id, Some(ReadSnapshot::from(7)));
        assert_eq!(action.target.occurrence, Some(1));
        assert_eq!(
            action.locality,
            decision_brief::BriefActionLocality::LocalMetadata
        );
        assert_eq!(session.state.as_deref(), Some("completed"));
        assert!(
            rows.iter().all(|row| {
                let value = &row.value;
                !value.contains("Failed ·")
                    && !value.to_ascii_lowercase().contains("run failed")
                    && !value.contains("Delegated review")
                    && !value.contains("edit")
                    && !value.contains("target")
            }),
            "{rows:?}"
        );
    }

    #[test]
    fn session_display_overview_known_failure_states_operation_once_and_keeps_scoped_references() {
        let mut session = session();
        session.state = Some("completed".into());
        session.worker_id = Some(WORKER.into());
        let mut snapshot = snapshot_with(vec![
            observation(
                "failed-check-event",
                10_000_000_000,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "failed".into(),
                },
            ),
            observation(
                "complete-after-failure",
                20_000_000_000,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ]);
        for row in &mut snapshot.observations {
            row.identity.worker_id = Some(WORKER.into());
            if row.event_id == "failed-check-event" {
                row.identity.operation_id = Some("op-failed-check-event".into());
            }
        }
        snapshot.history_snapshot_id = ReadSnapshot::from(9);
        let overview = pane(&mut snapshot, "pane.overview", Vec::new());
        let action =
            add_context_and_action_for_view(&mut snapshot, &overview, &session, true).unwrap();
        let rows = &snapshot.panes[&overview].rows;
        assert_compact_overview(rows);
        assert_eq!(rows[0].label, "Failed operation");
        assert_eq!(rows[0].value, "Check test failed. Recovery unknown.");
        assert_eq!(rows[1].value, "Inspect the failed operation and its cause.");
        assert_eq!(rows[2].value, "Enter · Open exact evidence");
        assert_eq!(action.key, "Enter");
        assert_eq!(action.label, "Open exact evidence");
        assert_eq!(action.target.source_id, SOURCE);
        assert_eq!(action.target.session_id, SESSION);
        assert_eq!(action.target.worker_id.as_deref(), Some(WORKER));
        assert_eq!(action.target.turn_id.as_deref(), Some(TURN));
        assert_eq!(
            action.target.operation_id.as_deref(),
            Some("op-failed-check-event")
        );
        assert_eq!(action.target.event_id, "failed-check-event");
        assert_eq!(action.target.revision, 0);
        assert_eq!(action.target.snapshot_id, Some(ReadSnapshot::from(9)));
        assert_eq!(action.target.occurrence, Some(1));
        assert_eq!(
            action.target.operation_label.as_deref(),
            Some("Check · test")
        );
        assert_eq!(
            action.target.cause_label.as_deref(),
            Some("Check test failed")
        );
        let plain = rows
            .iter()
            .map(|row| row.value.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(plain.matches("test").count(), 1, "{plain}");
        assert_eq!(session.state.as_deref(), Some("completed"));
        let brief = decision_brief::session_overview_owner(
            &session,
            &snapshot.observations.iter().collect::<Vec<_>>(),
        )
        .map(|owner| {
            let evidence: Vec<&Observation> = snapshot.observations.iter().collect();
            let work = summary_for(&session, &evidence, false);
            decision_brief::project_session_overview_brief(
                &evidence,
                &work,
                &owner,
                Some(ReadSnapshot::from(9)),
                None,
                false,
            )
        })
        .unwrap();
        let rendered = brief.overview_for(Some(&summary_for(
            &session,
            &snapshot.observations.iter().collect::<Vec<_>>(),
            false,
        )));
        let references = rendered
            .references
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(references.contains("failed-check-event"), "{references}");
        assert!(references.contains("Snapshot"), "{references}");
        assert!(references.contains("Revision"), "{references}");
        assert!(
            references.contains("Source")
                && references.contains("Session")
                && references.contains("Worker")
                && references.contains("Turn"),
            "{references}"
        );
    }

    #[test]
    fn session_display_overview_missing_evidence_has_no_action_or_dead_key() {
        let mut session = session();
        session.state = Some("completed".into());
        let mut snapshot = snapshot_with(Vec::new());
        snapshot.history_snapshot_id = ReadSnapshot::from(9);
        let overview = pane(&mut snapshot, "pane.overview", Vec::new());
        let action = add_context_and_action_for_view(&mut snapshot, &overview, &session, true);
        let rows = &snapshot.panes[&overview].rows;
        assert!(action.is_none());
        assert_compact_overview(rows);
        assert_eq!(rows.len(), 2);
        assert!(row_value(rows, "Action").is_none());
        assert_eq!(rows[0].value, "No retained evidence for this scope.");
        assert_eq!(session.state.as_deref(), Some("completed"));
    }

    #[test]
    fn session_display_overview_denied_failure_keeps_action_local_without_private_text() {
        let mut session = session();
        session.state = Some("completed".into());
        let mut snapshot = snapshot_with(vec![
            observation(
                "denied-attempt",
                10_000_000_000,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "denied".into(),
                    operation: Some("private-command-name".into()),
                },
            ),
            observation(
                "complete-after-denial",
                20_000_000_000,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ]);
        snapshot.history_snapshot_id = ReadSnapshot::from(7);
        let overview = pane(&mut snapshot, "pane.overview", Vec::new());
        let action =
            add_context_and_action_for_view(&mut snapshot, &overview, &session, true).unwrap();
        let rows = &snapshot.panes[&overview].rows;
        assert_compact_overview(rows);
        assert_eq!(rows[0].value, "Shell command denied. Recovery unknown.");
        assert_eq!(
            action.locality,
            decision_brief::BriefActionLocality::DeniedLocal
        );
        assert_eq!(action.local_reason, Some("denied result stays local"));
        assert_eq!(action.target.event_id, "denied-attempt");
        for row in rows {
            assert!(!row.value.contains("private-command-name"), "{row:?}");
        }
        assert!(
            !action
                .target
                .operation_label
                .as_deref()
                .unwrap_or("")
                .contains("private-command-name")
        );
        assert!(
            !action
                .target
                .cause_label
                .as_deref()
                .unwrap_or("")
                .contains("private-command-name")
        );
    }

    #[test]
    fn session_display_anonymous_runs_use_project_runtime_start_and_stay_selectable() {
        let mut identities = Vec::new();
        for index in 0..24_u64 {
            let mut run = session();
            run.session_id = format!("anonymous-{index}");
            run.project_path = Some("/work/payments-api".into());
            run.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
            run.updated_at_unix_ns = (index + 1) * 10_000_000_000;
            let mut started = observation(
                "start",
                (index + 1) * 10_000_000_000,
                ObservationKind::SessionStarted,
            );
            started.identity.worker_id = None;
            let identity = session_identity(
                &run,
                &[&started],
                false,
                RequestDisclosure::NotAuthorized,
                Some("PRIVATE REQUEST CANARY"),
            );
            assert!(identity.title.is_none());
            assert_eq!(identity.project.as_deref(), Some("payments-api"));
            assert!(
                identity.excerpt.is_none(),
                "no excerpt without authorization"
            );
            let headline = identity.headline();
            assert!(headline.starts_with("payments-api · Agent"), "{headline}");
            assert!(headline.contains("started "), "{headline}");
            assert!(!headline.contains("Untitled"), "{headline}");
            assert!(!headline.contains("Unnamed"), "{headline}");
            assert!(!headline.contains("PRIVATE REQUEST CANARY"), "{headline}");
            identities.push(identity);
        }
        let keys: BTreeSet<(&str, &str, Option<&str>)> =
            identities.iter().map(|i| i.key()).collect();
        assert_eq!(
            keys.len(),
            24,
            "every anonymous run keeps a distinct exact key"
        );
        let headlines: BTreeSet<String> = identities
            .iter()
            .map(|identity| identity.headline())
            .collect();
        assert_eq!(headlines.len(), 24, "start distinguishes anonymous runs");
    }

    #[test]
    fn session_display_request_excerpt_requires_authorization_and_never_titles() {
        let mut session = session();
        session.task_title = Some("".into());
        session.native_context = Some(Box::new(NativeSessionContext {
            last_activity: Some("REVOKED PROMPT CANARY".into()),
            ..NativeSessionContext::default()
        }));
        let empty: [Observation; 0] = [];
        let refs: Vec<&Observation> = empty.iter().collect();
        let authorized = session_identity(
            &session,
            &refs,
            false,
            RequestDisclosure::Authorized,
            Some("Inspect the checkout screenshot"),
        );
        assert_eq!(
            authorized.excerpt.as_deref(),
            Some("Inspect the checkout screenshot")
        );
        assert!(
            authorized.title.is_none(),
            "excerpt is never a fallback title"
        );
        let revoked = session_identity(
            &session,
            &refs,
            false,
            RequestDisclosure::Revoked,
            Some("Inspect the checkout screenshot"),
        );
        assert!(revoked.excerpt.is_none());
        assert!(revoked.title.is_none());
        assert!(!revoked.headline().contains("Inspect the checkout"));
        assert!(!revoked.headline().contains("REVOKED PROMPT CANARY"));
        // A revoked/identifier-like title also never becomes the fallback.
        let mut identified = session.clone();
        identified.task_title = Some("bce737f5-19c9-4eb8-88b2-364d2bb58c31".into());
        let identity = session_identity(
            &identified,
            &refs,
            false,
            RequestDisclosure::Revoked,
            Some("Inspect the checkout screenshot"),
        );
        assert!(identity.title.is_none());
        assert!(request_excerpt(Some("text"), RequestDisclosure::NotAuthorized).is_none());
    }

    #[test]
    fn session_display_identity_falls_back_to_project_then_runtime() {
        let empty: [Observation; 0] = [];
        let refs: Vec<&Observation> = empty.iter().collect();
        let mut titled = session();
        titled.task_title = Some("  Fix   checkout  ".into());
        titled.project_path = Some("/work/storefront".into());
        titled.project_origin = Some(ProjectOrigin::NativeRecordedWorkspace);
        let identity = session_identity(
            &titled,
            &refs,
            false,
            RequestDisclosure::NotAuthorized,
            None,
        );
        assert_eq!(identity.title.as_deref(), Some("Fix checkout"));
        assert_eq!(identity.headline(), "Fix checkout · Agent");

        let anonymous = session();
        let fallback = session_identity(
            &anonymous,
            &refs,
            false,
            RequestDisclosure::NotAuthorized,
            None,
        );
        assert_eq!(fallback.headline(), "Agent session");
    }

    #[test]
    fn session_display_review_omitted_when_unknown_and_parent_without_kind_is_explicit() {
        let mut session = session();
        session.review_status_known = false;
        session.parent_session_id = Some("parent-1".into());
        let mut snapshot = snapshot_with(Vec::new());
        let details = pane(&mut snapshot, "pane.details", Vec::new());
        let references = summarize_details(&mut snapshot, &details, &session).unwrap();
        let rows = &snapshot.panes[&details].rows;
        assert!(row_value(rows, "Review").is_none());
        assert_eq!(row_value(rows, "Parent"), Some("Recorded parent"));
        assert_eq!(row_value(&references, "Parent session"), Some("parent-1"));
    }
}
