//! Findings from one bounded page of typed retained evidence.

use agenturm_kernel::native_review::{InternalReviewState, NativeRequestKind, NativeRequestState};
use agenturm_kernel::{
    ExtensionId, MetricRow, Observation, ObservationKind, ObservationPosition, ObservationScope,
    ReadSnapshot, Snapshot, TraceStatus,
};
use agenturm_store::{
    EvalQuery, SelectedEvalPage, SelectedEvalQuery, TelemetryLogText, TelemetryLogTextBinding,
    TelemetryLogTextSelection,
};
use agenturm_ui::{
    EvaluationDetailEntry, FindingAvailability, FindingEvaluation, FindingGroup, FindingOccurrence,
    FindingSource, FindingsPage, PromptDelivery, TelemetryLogEntry, TelemetrySpanEntry,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

/// Reader-level private capture availability for findings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FindingCaptureAccess {
    Allowed,
    RecordedMetadataOnly,
    /// The reader has no private capture capability; this is not a permission denial.
    Unavailable,
}

impl FindingCaptureAccess {
    fn denied(self) -> FindingAvailability {
        match self {
            Self::Allowed => FindingAvailability::Unavailable,
            Self::RecordedMetadataOnly => FindingAvailability::RecordedMetadataOnly,
            Self::Unavailable => FindingAvailability::Unavailable,
        }
    }
}

/// Outcome of the existing command-source reader for one exact occurrence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum CommandReferenceOutcome {
    Available(String),
    Unsupported,
    Unavailable,
    SourceUnavailable,
}

/// One occurrence's source selector and the typed availability established by
/// the reader. Absence of a selector is never used alone to infer a reason.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct FindingEvidence {
    pub source: Option<FindingSource>,
    pub availability: FindingAvailability,
}

impl FindingEvidence {
    pub(super) fn available(source: FindingSource) -> Self {
        Self {
            source: Some(source),
            availability: FindingAvailability::Available,
        }
    }

    pub(super) fn unavailable(availability: FindingAvailability) -> Self {
        Self {
            source: None,
            availability,
        }
    }
}

/// Classify source availability from the closed typed observation contract and
/// the reader's own capture capability. Provider adapters remain responsible
/// for emitting the evidence they support.
pub(super) fn resolve_evidence(
    row: &Observation,
    snapshot_id: ReadSnapshot,
    access: FindingCaptureAccess,
    telemetry_history: Option<&str>,
    command: impl FnOnce(&Observation, ReadSnapshot) -> CommandReferenceOutcome,
) -> FindingEvidence {
    use ObservationKind as Kind;
    match &row.kind {
        Kind::Tool {
            category, result, ..
        } if category == "shell" && failure(result) => {
            if access != FindingCaptureAccess::Allowed {
                return FindingEvidence::unavailable(access.denied());
            }
            match command(row, snapshot_id) {
                CommandReferenceOutcome::Available(reference) => {
                    FindingEvidence::available(FindingSource::Command(reference))
                }
                CommandReferenceOutcome::Unsupported => {
                    FindingEvidence::unavailable(FindingAvailability::Unsupported)
                }
                CommandReferenceOutcome::Unavailable => {
                    FindingEvidence::unavailable(FindingAvailability::Unavailable)
                }
                CommandReferenceOutcome::SourceUnavailable => {
                    FindingEvidence::unavailable(FindingAvailability::SourceUnavailable)
                }
            }
        }
        Kind::Tool { .. } | Kind::McpCall { .. } => {
            FindingEvidence::unavailable(FindingAvailability::Unsupported)
        }
        Kind::TraceSpan(span) if span.status == TraceStatus::Error => {
            if access != FindingCaptureAccess::Allowed {
                return FindingEvidence::unavailable(access.denied());
            }
            let Some(identity) = telemetry_history else {
                return FindingEvidence::unavailable(FindingAvailability::SourceUnavailable);
            };
            match telemetry_source(row, snapshot_id, identity) {
                Some(source) => FindingEvidence::available(source),
                None => FindingEvidence::unavailable(FindingAvailability::Unavailable),
            }
        }
        Kind::OtlpErrorLog(_) => {
            if access != FindingCaptureAccess::Allowed {
                return FindingEvidence::unavailable(access.denied());
            }
            let Some(identity) = telemetry_history else {
                return FindingEvidence::unavailable(FindingAvailability::SourceUnavailable);
            };
            match log_source(row, snapshot_id, identity) {
                Some(source) => FindingEvidence::available(source),
                None => FindingEvidence::unavailable(FindingAvailability::Unavailable),
            }
        }
        Kind::OtlpActivityLog(_) => {
            FindingEvidence::unavailable(FindingAvailability::RecordedMetadataOnly)
        }
        Kind::Check { .. }
        | Kind::Lifecycle { .. }
        | Kind::Diagnostic { .. }
        | Kind::NativeRequest(_)
        | Kind::InternalReview(_) => {
            FindingEvidence::unavailable(FindingAvailability::RecordedMetadataOnly)
        }
        _ => FindingEvidence::unavailable(FindingAvailability::Unavailable),
    }
}

// A producer event ID has meaning only within that source and native scope.
// Keep corrections pinned to the same complete scope even if other providers
// use matching IDs or clocks.
type Anchor<'a> = (
    &'a ExtensionId,
    bool,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
);

fn anchor(row: &Observation) -> Anchor<'_> {
    let identity = &row.identity;
    (
        &row.harness_id,
        identity.scope == ObservationScope::Session,
        identity.session_id.as_deref(),
        identity.turn_id.as_deref(),
        identity.worker_id.as_deref(),
        identity.operation_id.as_deref(),
    )
}

#[cfg(test)]
pub(super) fn project(
    snapshot: &Snapshot,
    source: impl Fn(&Observation, ReadSnapshot) -> Option<FindingSource>,
) -> FindingsPage {
    project_impl(
        snapshot,
        |row, snapshot_id| match source(row, snapshot_id) {
            Some(source) => FindingEvidence::available(source),
            None => FindingEvidence::unavailable(FindingAvailability::Unavailable),
        },
        |_, _| FindingAvailability::Unavailable,
    )
}

pub(super) fn project_evidence(
    snapshot: &Snapshot,
    evidence: impl Fn(&Observation, ReadSnapshot) -> FindingEvidence,
) -> FindingsPage {
    project_impl(snapshot, &evidence, |row, snapshot_id| {
        evidence(row, snapshot_id).availability
    })
}

fn project_impl(
    snapshot: &Snapshot,
    evidence: impl Fn(&Observation, ReadSnapshot) -> FindingEvidence,
    unpaired_availability: impl Fn(&Observation, ReadSnapshot) -> FindingAvailability,
) -> FindingsPage {
    let mut latest = BTreeMap::new();
    for row in &snapshot.observations {
        let retained = latest
            .entry((anchor(row), row.event_id.as_str()))
            .or_insert(row);
        if (row.revision, row.observed_at_unix_ns)
            > (retained.revision, retained.observed_at_unix_ns)
        {
            *retained = row;
        }
    }
    let companions = latest
        .values()
        .copied()
        .filter_map(|row| Some((companion(row, false)?, row)))
        .collect::<BTreeMap<_, _>>();
    let mut paired = BTreeMap::<_, Vec<_>>::new();
    let mut grouped = BTreeSet::new();
    for row in latest.values().copied() {
        if let Some(primary) = companion(row, true).and_then(|key| companions.get(&key)) {
            grouped.insert((anchor(row), row.event_id.as_str()));
            paired
                .entry((anchor(primary), primary.event_id.as_str()))
                .or_default()
                .push(row);
        }
    }
    let mut groups = BTreeMap::new();
    for row in latest.into_values() {
        let event_key = (anchor(row), row.event_id.as_str());
        if grouped.contains(&event_key) {
            continue;
        }
        let Some((kind, severity, signal, details)) = signal(row) else {
            continue;
        };
        let key = (row.harness_id.clone(), kind, severity.to_owned(), signal);
        let related = paired.remove(&event_key).unwrap_or_default();
        let protected_source = if codex_failed_command(row)
            || failed_span(row)
            || matches!(row.kind, ObservationKind::OtlpErrorLog(_))
        {
            Some(row)
        } else {
            related
                .iter()
                .copied()
                .find(|row| codex_failed_command(row))
        };
        let resolved = match protected_source {
            Some(candidate) => {
                let resolved = evidence(candidate, snapshot.history_snapshot_id);
                let source = resolved.source.map(|selector| match selector {
                    FindingSource::Command(reference) if candidate.event_id != row.event_id => {
                        FindingSource::CompanionCommand {
                            reference,
                            position: position(candidate, snapshot.history_snapshot_id),
                        }
                    }
                    selector => selector,
                });
                let availability = if source.is_some() {
                    FindingAvailability::Available
                } else if resolved.availability == FindingAvailability::Available {
                    FindingAvailability::Unavailable
                } else {
                    resolved.availability
                };
                (source, availability)
            }
            None => (
                None,
                unpaired_availability(row, snapshot.history_snapshot_id),
            ),
        };
        let occurrence = FindingOccurrence {
            position: position(row, snapshot.history_snapshot_id),
            identity: row.identity.clone(),
            evaluation: None,
            details,
            related_signals: related
                .into_iter()
                .filter_map(|related| {
                    let (kind, _, label, _) = self::signal(related)?;
                    Some((
                        format!("{kind} · {label}"),
                        position(related, snapshot.history_snapshot_id),
                    ))
                })
                .collect(),
            source: resolved.0,
            availability: resolved.1,
        };
        groups.entry(key).or_insert_with(Vec::new).push(occurrence);
    }
    let mut groups = groups
        .into_iter()
        .map(|((source_id, kind, severity, signal), mut occurrences)| {
            occurrences.sort_unstable_by(|left, right| {
                let left = &left.position;
                let right = &right.position;
                (right.observed_at_unix_ns, &right.event_id, right.revision).cmp(&(
                    left.observed_at_unix_ns,
                    &left.event_id,
                    left.revision,
                ))
            });
            FindingGroup {
                source_id,
                kind,
                severity,
                signal,
                occurrences,
            }
        })
        .collect::<Vec<_>>();
    sort_groups(&mut groups);
    FindingsPage {
        groups,
        snapshot_id: snapshot.history_snapshot_id,
        scanned: snapshot.observations.len(),
        has_older: snapshot.observations_truncated,
        evaluation_partial: false,
        retained_mode: agenturm_kernel::retained_history::RetainedFindingMode::BoundedScan,
    }
}

fn position(row: &Observation, snapshot_id: ReadSnapshot) -> ObservationPosition {
    ObservationPosition {
        observed_at_unix_ns: row.observed_at_unix_ns,
        harness_id: row.harness_id.as_str().into(),
        event_id: row.event_id.clone(),
        revision: row.revision,
        snapshot_id,
    }
}

fn sort_groups(groups: &mut [FindingGroup]) {
    groups.sort_by(|left, right| {
        let order = |group: &FindingGroup| {
            let severity = match group.severity.as_str() {
                "error" => 0,
                "warning" => 1,
                _ => 2,
            };
            (
                severity,
                Reverse(group.occurrences[0].position.observed_at_unix_ns),
            )
        };
        order(left).cmp(&order(right))
    });
}

/// Query only distinct trace keys selected by the loaded evidence page.
/// Evaluation metadata is current at each read; its revision is independent
/// of the observation revision and selected trace evidence watermark.
pub(super) fn include_failed_evaluations(
    page: &mut FindingsPage,
    snapshot: &Snapshot,
    access: FindingCaptureAccess,
    history_bound: bool,
    read: impl Fn(&ExtensionId, &SelectedEvalQuery) -> Result<Option<SelectedEvalPage>, String>,
) {
    let private = access == FindingCaptureAccess::Allowed && history_bound;
    const MAX_EVAL_TRACES: usize = 12;
    let mut traces = BTreeSet::new();
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for row in snapshot.observations.iter().rev() {
        let ObservationKind::TraceSpan(span) = &row.kind else {
            continue;
        };
        if !row.harness_id.as_str().starts_with("otlp.")
            || row.identity.scope != ObservationScope::Session
            || !traces.insert((&row.harness_id, span.trace_id.as_str()))
        {
            continue;
        }
        if traces.len() > MAX_EVAL_TRACES {
            page.evaluation_partial = true;
            break;
        }
        let query = SelectedEvalQuery {
            trace_id: span.trace_id.clone(),
            evidence_snapshot: page.snapshot_id,
            view: EvalQuery::History {
                trace_id: span.trace_id.clone(),
                before_revision: None,
                limit: 1,
            },
        };
        let selected = match read(&row.harness_id, &query) {
            Ok(Some(selected)) => selected,
            Ok(None) => {
                page.evaluation_partial = true;
                continue;
            }
            Err(_) => {
                page.evaluation_partial = true;
                break;
            }
        };
        let Some(result) = selected.page.outcomes.into_iter().next() else {
            continue;
        };
        if result.trace_source_id != row.harness_id
            || result.outcome.trace_id != span.trace_id
            || selected.current_revision != Some(result.revision)
        {
            page.evaluation_partial = true;
            continue;
        }
        if result.outcome.passed {
            continue;
        }
        let (source, availability) = if !private {
            (
                None,
                if access == FindingCaptureAccess::Allowed {
                    FindingAvailability::SourceUnavailable
                } else {
                    access.denied()
                },
            )
        } else {
            match result.detail_selection {
                None => (None, FindingAvailability::NotCaptured),
                Some(detail)
                    if detail.trace_source_id == row.harness_id
                        && detail.trace_id == span.trace_id
                        && detail.revision == result.revision
                        && detail.snapshot_id.incarnation() == page.snapshot_id.incarnation()
                        && detail.snapshot_id.watermark() >= page.snapshot_id.watermark() =>
                {
                    (
                        Some(FindingSource::Evaluation(Box::new(EvaluationDetailEntry {
                            source: detail.trace_source_id,
                            trace_id: detail.trace_id,
                            revision: detail.revision,
                            receipt_id: detail.receipt_id,
                            snapshot_id: detail.snapshot_id,
                        }))),
                        FindingAvailability::Available,
                    )
                }
                Some(_) => (None, FindingAvailability::Unavailable),
            }
        };
        let occurrence = FindingOccurrence {
            position: position(row, page.snapshot_id),
            identity: agenturm_kernel::ObservationIdentity::source(),
            evaluation: Some(FindingEvaluation {
                trace_id: span.trace_id.clone(),
                revision: result.revision,
            }),
            details: vec![metric("Verdict", "Failed")],
            related_signals: Vec::new(),
            source,
            availability,
        };
        groups
            .entry(row.harness_id.clone())
            .or_default()
            .push(occurrence);
    }
    page.groups.extend(
        groups
            .into_iter()
            .map(|(source_id, occurrences)| FindingGroup {
                source_id,
                kind: "Evaluation",
                severity: "error".into(),
                signal: "Evaluation did not pass".into(),
                occurrences,
            }),
    );
    sort_groups(&mut page.groups);
}

pub(super) fn telemetry_source(
    row: &Observation,
    snapshot_id: ReadSnapshot,
    history_identity: &str,
) -> Option<FindingSource> {
    if !failed_span(row) {
        return None;
    }
    let entry = TelemetrySpanEntry::from_observation(row, snapshot_id, history_identity)?;
    Some(FindingSource::Telemetry(Box::new(entry)))
}

pub(super) fn log_source(
    row: &Observation,
    snapshot_id: ReadSnapshot,
    history_identity: &str,
) -> Option<FindingSource> {
    let ObservationKind::OtlpErrorLog(log) = &row.kind else {
        return None;
    };
    if !row.harness_id.as_str().starts_with("otlp.")
        || row.revision != 0
        || row.identity.operation_id.is_some()
        || !log.is_valid_at(row.observed_at_unix_ns)
        || !log.matches_event(&row.event_id)
    {
        return None;
    }
    let native_source_id = log
        .target_source_id
        .as_deref()
        .map(ExtensionId::parse)
        .transpose()
        .ok()?;
    Some(FindingSource::Log(Box::new(TelemetryLogEntry {
        history_identity: history_identity.into(),
        source_id: row.harness_id.clone(),
        native_source_id,
        event_id: row.event_id.clone(),
        revision: row.revision,
        observed_at_unix_ns: row.observed_at_unix_ns,
        identity: row.identity.clone(),
        snapshot_id,
    })))
}

pub(super) fn log_selection(log: TelemetryLogEntry) -> TelemetryLogTextSelection {
    TelemetryLogTextSelection {
        history_identity: log.history_identity,
        binding: TelemetryLogTextBinding {
            source_id: log.source_id,
            native_source_id: log.native_source_id,
        },
        event_id: log.event_id,
        revision: log.revision,
        observed_at_unix_ns: log.observed_at_unix_ns,
        session_id: log.identity.session_id,
        turn_id: log.identity.turn_id,
        worker_id: log.identity.worker_id,
        snapshot_id: log.snapshot_id,
    }
}

pub(super) fn deliver_log_text(
    log: &TelemetryLogText,
    delivery: &mut PromptDelivery,
) -> Result<(), String> {
    serde_json::to_writer(&mut *delivery, &log.text)
        .map_err(|_| "Captured log text display closed")?;
    delivery
        .flush()
        .map_err(|_| "Captured log text display closed".into())
}

fn failed_span(row: &Observation) -> bool {
    matches!(&row.kind, ObservationKind::TraceSpan(span) if span.status == TraceStatus::Error)
}

fn codex_failed_command(row: &Observation) -> bool {
    matches!(&row.kind, ObservationKind::Tool { category, result, .. }
        if category == "shell" && failure(result))
        && row.event_id.starts_with("codex:")
        && row.event_id.ends_with(":tool")
        && row.identity.worker_id.is_none()
}

type Companion<'a> = (Anchor<'a>, &'a str, &'a str, u32, u64, &'a str);

/// Exact enrichments emitted from a single native record can replace its
/// generic tool finding. Other facts stay independent even at equal times.
fn companion(row: &Observation, generic: bool) -> Option<Companion<'_>> {
    let occurrence = &row.event_id;
    let identity = anchor(row);
    let operation = row.identity.operation_id.as_deref()?;
    let (category, result) = match (&row.kind, generic) {
        (
            ObservationKind::Tool {
                category, result, ..
            },
            true,
        ) => (category.as_str(), result.as_str()),
        (ObservationKind::McpCall { result, .. }, false) => ("mcp", result.as_str()),
        (ObservationKind::Check { result, .. }, false) => ("shell", result.as_str()),
        _ => return None,
    };
    let (origin, index) = if occurrence.starts_with("codex:") && matches!(category, "mcp" | "shell")
    {
        let suffix = match (generic, category) {
            (true, _) => ":tool",
            (false, "mcp") => ":mcp-call",
            (false, _) => ":check",
        };
        (occurrence.strip_suffix(suffix)?, category)
    } else if occurrence.starts_with("claude:") && category == "mcp" {
        let (origin, index) = occurrence.rsplit_once(if generic {
            ":tool-result-"
        } else {
            ":mcp-result-"
        })?;
        if index.is_empty() || !index.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        (origin, index)
    } else if occurrence.starts_with("pi:")
        && category == "shell"
        && operation
            .strip_prefix("pi-shell/")
            .is_some_and(native_digest)
    {
        // Pi's bashExecution emits both facts from the same native row.
        // Require that origin as well as the exact typed operation anchor.
        let suffix = if generic { ":shell" } else { ":check" };
        (occurrence.strip_suffix(suffix)?, category)
    } else if occurrence.strip_prefix("oc:").is_some_and(native_digest)
        && native_digest(operation)
        && matches!(category, "mcp" | "shell")
    {
        // OpenCode's native operation digest includes the stored part (or
        // inline tool) identity and is shared by its paired projections.
        (operation, category)
    } else {
        return None;
    };
    Some((
        identity,
        origin,
        index,
        row.revision,
        row.observed_at_unix_ns,
        result,
    ))
}

fn native_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

type Signal<'a> = (&'static str, &'a str, String, Vec<MetricRow>);

fn signal(row: &Observation) -> Option<Signal<'_>> {
    let observed = match &row.kind {
        ObservationKind::Diagnostic { code, severity } => (
            "Diagnostic",
            severity.as_str(),
            code.clone(),
            vec![metric("Code", code)],
        ),
        ObservationKind::Lifecycle { state, reason_code }
            if agenturm_kernel::is_failure_outcome(state) =>
        {
            (
                "Lifecycle",
                if state == "failed" {
                    "error"
                } else {
                    "interrupted"
                },
                reason_code
                    .as_deref()
                    .unwrap_or(if state == "failed" {
                        "Reported failure"
                    } else {
                        "Run interrupted"
                    })
                    .into(),
                reason_code
                    .iter()
                    .map(|reason| metric("Reason", reason))
                    .collect(),
            )
        }
        ObservationKind::Tool {
            category, result, ..
        } if failure(result) => (
            "Tool",
            severity(result),
            format!("{category} · {result}"),
            vec![metric("Result", result)],
        ),
        ObservationKind::Check { category, result } if result == "failed" => (
            "Check",
            "error",
            format!("{category} · failed"),
            vec![metric("Result", result)],
        ),
        ObservationKind::McpCall {
            method,
            server,
            tool,
            result,
            ..
        } if failure(result) => {
            let mut details = vec![metric("Method", method.as_str()), metric("Result", result)];
            details.extend(server.iter().map(|server| metric("Server", server)));
            details.extend(tool.iter().map(|tool| metric("Tool", tool)));
            let label = match (server, tool) {
                (Some(server), Some(tool)) => format!("{server} / {tool} · {result}"),
                _ => format!("{} · {result}", method.as_str()),
            };
            ("MCP", severity(result), label, details)
        }
        ObservationKind::TraceSpan(span) if span.status == TraceStatus::Error => {
            let mut details = vec![
                metric("Trace", &span.trace_id),
                metric("Span", &span.span_id),
            ];
            details.extend(
                span.target_source_id
                    .iter()
                    .map(|source| metric("Linked native source", source)),
            );
            ("Trace", "error", "Reported span error".into(), details)
        }
        ObservationKind::OtlpErrorLog(log) => {
            let mut details = vec![metric("Severity number", &log.severity_number.to_string())];
            for (label, value) in [
                ("Trace", log.trace_id.as_deref()),
                ("Span", log.span_id.as_deref()),
                ("Linked native source", log.target_source_id.as_deref()),
            ] {
                details.extend(value.map(|value| metric(label, value)));
            }
            for (label, value) in [
                ("Source timestamp ns", log.source_time_unix_ns),
                ("Reported observed ns", log.observed_time_unix_ns),
            ] {
                details.extend(value.map(|value| metric(label, &value.to_string())));
            }
            ("Error log", "error", "Recorded error log".into(), details)
        }
        ObservationKind::OtlpActivityLog(log) if log.reported_error => (
            "Activity",
            "error",
            "Reported activity error".into(),
            log.target_source_id
                .iter()
                .map(|source| metric("Linked native source", source))
                .collect(),
        ),
        ObservationKind::InternalReview(review)
            if review.state == InternalReviewState::Interrupted =>
        {
            let mut details = vec![metric("Review thread", &review.session_id)];
            for (label, value) in [
                ("Review turn", review.turn_id.as_deref()),
                ("Review worker", review.worker_id.as_deref()),
                ("Parent thread", review.parent_session_id.as_deref()),
            ] {
                details.extend(value.map(|value| metric(label, value)));
            }
            (
                "Review",
                "warning",
                "Internal review interrupted".into(),
                details,
            )
        }
        ObservationKind::NativeRequest(request)
            if request.state == NativeRequestState::Requested =>
        {
            let label = match request.request_kind {
                NativeRequestKind::Approval => "Approval requested",
                NativeRequestKind::UserInput => "User input requested",
            };
            (
                "Request",
                "warning",
                label.into(),
                vec![metric("Request ID", &request.request_id)],
            )
        }
        _ => return None,
    };
    Some(observed)
}

fn failure(result: &str) -> bool {
    matches!(result, "failed" | "denied")
}

fn severity(result: &str) -> &'static str {
    if result == "denied" {
        "warning"
    } else {
        "error"
    }
}

fn metric(label: &str, value: &str) -> MetricRow {
    MetricRow {
        label: label.into(),
        value: value.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{McpMethod, ObservationIdentity};
    use serde_json::json;

    fn project(snapshot: &Snapshot) -> FindingsPage {
        super::project(snapshot, |_, _| None)
    }

    #[test]
    fn error_logs_are_source_findings_and_only_the_generic_receipt_can_request_text() {
        use agenturm_kernel::telemetry_summary::{OtlpActivityLog, OtlpErrorLog};
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let trace_id = "a".repeat(32);
        let event_id = format!("otlp-error-log:{}", "c".repeat(64));
        let generic = Observation {
            harness_id: source.clone(),
            event_id: event_id.clone(),
            revision: 0,
            identity: ObservationIdentity::source(),
            observed_at_unix_ns: 0,
            kind: ObservationKind::OtlpErrorLog(OtlpErrorLog {
                severity_number: 17,
                source_time_unix_ns: None,
                observed_time_unix_ns: None,
                trace_id: Some(trace_id.clone()),
                span_id: None,
                target_source_id: None,
            }),
        };
        let activity = Observation {
            event_id: format!("otlp-log:{}", "d".repeat(64)),
            identity: ObservationIdentity::session("recorded-session"),
            observed_at_unix_ns: 42,
            kind: ObservationKind::OtlpActivityLog(OtlpActivityLog {
                reported_error: true,
                target_source_id: None,
                usage: None,
                cost: None,
            }),
            ..generic.clone()
        };
        let snapshot = Snapshot {
            observations: vec![generic.clone(), activity],
            history_snapshot_id: 77.into(),
            ..Snapshot::default()
        };
        let findings = super::project(&snapshot, |row, at| log_source(row, at, "exact-history"));
        assert_eq!(findings.groups.len(), 2);
        let group = findings
            .groups
            .iter()
            .find(|group| group.kind == "Error log")
            .unwrap();
        let record = &group.occurrences[0];
        assert_eq!(
            record
                .details
                .iter()
                .find(|row| row.label == "Trace")
                .unwrap()
                .value,
            trace_id
        );
        let Some(FindingSource::Log(log)) = record.source.clone() else {
            panic!("source-scoped log should remain revealable");
        };
        let selected = log_selection(*log);
        assert_eq!(selected.binding.source_id, source);
        assert_eq!(selected.history_identity, "exact-history");
        assert_eq!(selected.event_id, event_id);
        assert_eq!(selected.snapshot_id, 77.into());
        assert_eq!(selected.observed_at_unix_ns, 0);
        assert_eq!(selected.session_id, None);
        assert_eq!(selected.turn_id, None);
        assert_eq!(selected.worker_id, None);
        let activity = findings
            .groups
            .iter()
            .find(|group| group.kind == "Activity")
            .unwrap();
        assert!(activity.occurrences[0].source.is_none());
        assert!(
            log_source(
                &Observation {
                    revision: 1,
                    ..generic
                },
                77.into(),
                "exact-history"
            )
            .is_none()
        );
    }

    fn row(
        source: &str,
        id: &str,
        worker: &str,
        revision: u32,
        kind: ObservationKind,
    ) -> Observation {
        let mut identity = ObservationIdentity::session("shared-session");
        identity.turn_id = Some("shared-turn".into());
        identity.worker_id = Some(worker.into());
        identity.operation_id = Some("shared-operation".into());
        Observation {
            harness_id: ExtensionId::parse(source).unwrap(),
            event_id: id.into(),
            revision,
            identity,
            observed_at_unix_ns: 42,
            kind,
        }
    }

    #[test]
    fn failed_evaluation_findings_keep_source_trace_revision_without_inferred_ownership() {
        use agenturm_store::{EvalDetailSelection, EvalOutcome, EvalPage, RetainedEvalOutcome};
        let trace_id = "a".repeat(32);
        let make_span = |source, span: &str| {
            let span_id = span.repeat(16);
            row(
                source,
                &format!("otlp:{trace_id}:{span_id}"),
                "private-sibling-owner",
                0,
                ObservationKind::TraceSpan(agenturm_kernel::TraceSpan {
                    trace_id: trace_id.clone(),
                    span_id,
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: 1,
                    status: TraceStatus::Ok,
                }),
            )
        };
        let snapshot = Snapshot {
            observations: vec![
                make_span("otlp.failed", "b"),
                make_span("otlp.passed", "b"),
                make_span("otlp.failed", "c"),
            ],
            history_snapshot_id: 14.into(),
            ..Snapshot::default()
        };
        let mut page = project(&snapshot);
        assert!(page.groups.is_empty());
        let reads = std::cell::Cell::new(0);
        let revision = u64::from(u32::MAX) + 1;
        include_failed_evaluations(
            &mut page,
            &snapshot,
            FindingCaptureAccess::Allowed,
            true,
            |source, query| {
                reads.set(reads.get() + 1);
                assert_eq!(query.trace_id, trace_id);
                assert_eq!(query.evidence_snapshot, 14.into());
                let passed = source.as_str() == "otlp.passed";
                Ok(Some(SelectedEvalPage {
                    current_revision: Some(revision),
                    page: EvalPage {
                        outcomes: vec![RetainedEvalOutcome {
                            trace_source_id: source.clone(),
                            revision,
                            outcome: EvalOutcome {
                                trace_id: trace_id.clone(),
                                passed,
                                task_id: None,
                                provider_model: None,
                                scores: Vec::new(),
                            },
                            detail_selection: Some(EvalDetailSelection {
                                trace_source_id: source.clone(),
                                trace_id: trace_id.clone(),
                                revision,
                                receipt_id: "d".repeat(32),
                                snapshot_id: 15.into(),
                            }),
                        }],
                        next_trace_id: None,
                        next_before_revision: None,
                    },
                }))
            },
        );
        assert_eq!(reads.get(), 2);
        assert!(!page.evaluation_partial);
        assert_eq!(page.groups.len(), 1);
        let group = &page.groups[0];
        assert_eq!(group.source_id.as_str(), "otlp.failed");
        assert_eq!(group.occurrences.len(), 1);
        let occurrence = &group.occurrences[0];
        assert_eq!(occurrence.identity, ObservationIdentity::source());
        assert_eq!(occurrence.evaluation.as_ref().unwrap().revision, revision);
        assert!(
            matches!(&occurrence.source, Some(FindingSource::Evaluation(detail))
            if detail.trace_id == trace_id && detail.revision == revision && detail.snapshot_id == 15.into())
        );
    }

    fn tool(category: &str, result: &str) -> ObservationKind {
        ObservationKind::Tool {
            category: category.into(),
            result: result.into(),
            operation: None,
        }
    }

    #[test]
    fn findings_keep_exact_scope_and_latest_loaded_correction() {
        let left = "harness.left";
        let right = "harness.right";
        let shared = "shared-event";
        let first = row(left, shared, "worker-a", 2, tool("shell", "failed"));
        let snapshot = Snapshot {
            observations: vec![
                first.clone(),
                row(left, shared, "worker-a", 1, tool("shell", "failed")),
                row(left, shared, "worker-b", 1, tool("shell", "failed")),
                first,
                row(right, shared, "worker-a", 1, tool("shell", "failed")),
                row(left, "corrected", "worker-a", 0, tool("shell", "failed")),
                row(left, "corrected", "worker-a", 1, tool("shell", "succeeded")),
                row(
                    left,
                    "independent-check",
                    "worker-a",
                    0,
                    ObservationKind::Check {
                        category: "test".into(),
                        result: "failed".into(),
                    },
                ),
                row(
                    left,
                    "not-a-finding",
                    "worker-a",
                    0,
                    ObservationKind::Message {
                        role: "user".into(),
                    },
                ),
            ],
            history_snapshot_id: 87.into(),
            observations_truncated: true,
            ..Snapshot::default()
        };
        let page = project(&snapshot);
        assert_eq!(page.scanned, 9);
        assert!(page.has_older);
        assert_eq!(page.groups.len(), 3);
        let group = page
            .groups
            .iter()
            .find(|group| group.source_id.as_str() == left && group.kind == "Tool")
            .unwrap();
        assert_eq!(group.occurrences.len(), 2);
        let selected = &group.occurrences[0];
        assert_eq!(selected.position.harness_id, left);
        assert_eq!(selected.position.event_id, shared);
        assert_eq!(selected.position.revision, 2);
        assert_eq!(selected.position.snapshot_id, 87.into());
        assert_eq!(
            selected.identity.session_id.as_deref(),
            Some("shared-session")
        );
        assert_eq!(selected.identity.turn_id.as_deref(), Some("shared-turn"));
        assert_eq!(selected.identity.worker_id.as_deref(), Some("worker-a"));
        assert_eq!(
            group.occurrences[1].identity.worker_id.as_deref(),
            Some("worker-b")
        );
        assert_eq!(
            page.groups
                .iter()
                .find(|group| group.source_id.as_str() == right)
                .unwrap()
                .occurrences
                .len(),
            1
        );
    }

    #[test]
    fn pi_shell_and_check_require_the_same_native_origin_and_exact_scope() {
        let pi_row = |source, id, worker, kind| {
            let mut row = row(source, id, worker, 0, kind);
            row.identity.operation_id = Some(format!("pi-shell/{}", "a".repeat(64)));
            row
        };
        let shell = tool("shell", "failed");
        let check = ObservationKind::Check {
            category: "test".into(),
            result: "failed".into(),
        };
        let src = "harness.pi.fixture";
        let tool_event = "pi:origin:record-9:shell";
        let check_event = "pi:origin:record-9:check";
        let page = project(&Snapshot {
            observations: vec![
                pi_row(src, tool_event, "worker-a", shell.clone()),
                pi_row(src, check_event, "worker-a", check.clone()),
                pi_row(src, "pi:origin:record-10:check", "worker-a", check.clone()),
                pi_row(src, check_event, "worker-b", check.clone()),
                pi_row("harness.pi.sibling", tool_event, "worker-a", shell),
            ],
            ..Snapshot::default()
        });
        let occurrences: Vec<_> = page
            .groups
            .iter()
            .flat_map(|group| &group.occurrences)
            .collect();
        assert_eq!(occurrences.len(), 4);
        let grouped: Vec<_> = occurrences
            .iter()
            .filter(|row| !row.related_signals.is_empty())
            .collect();
        let [checked] = grouped.as_slice() else {
            panic!("only the proven pair should group")
        };
        assert_eq!(checked.position.event_id, check_event);
        let [(label, position)] = checked.related_signals.as_slice() else {
            panic!("expected exactly one companion")
        };
        assert_eq!(label, "Tool · shell · failed");
        assert_eq!(position.event_id, tool_event);
        assert_eq!(position.harness_id, src);
    }

    #[test]
    fn pi_failure_and_abort_remain_distinct_findings_on_the_exact_worker_turn() {
        let failed = row(
            "harness.pi",
            "pi-stop-error",
            "pi-worker",
            0,
            ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: Some("pi_stop_error".into()),
            },
        );
        let interrupted = row(
            "harness.codex",
            "codex-abort",
            "codex-worker",
            0,
            ObservationKind::Lifecycle {
                state: "interrupted".into(),
                reason_code: Some("codex_turn_aborted".into()),
            },
        );
        let page = project(&Snapshot {
            history_snapshot_id: 51.into(),
            observations: vec![failed, interrupted],
            ..Snapshot::default()
        });
        let failure = page
            .groups
            .iter()
            .find(|group| group.signal == "pi_stop_error")
            .unwrap();
        assert_eq!(failure.kind, "Lifecycle");
        assert_eq!(failure.severity, "error");
        assert_eq!(failure.source_id.as_str(), "harness.pi");
        assert_eq!(
            failure.occurrences[0].identity.worker_id.as_deref(),
            Some("pi-worker")
        );
        assert_eq!(
            failure.occurrences[0].identity.turn_id.as_deref(),
            Some("shared-turn")
        );

        let abort = page
            .groups
            .iter()
            .find(|group| group.signal == "codex_turn_aborted")
            .unwrap();
        assert_eq!(abort.kind, "Lifecycle");
        assert_eq!(abort.severity, "interrupted");
        assert_eq!(abort.source_id.as_str(), "harness.codex");
        assert_eq!(
            abort.occurrences[0].identity.worker_id.as_deref(),
            Some("codex-worker")
        );
        assert_eq!(
            abort.occurrences[0].identity.turn_id.as_deref(),
            Some("shared-turn")
        );
    }

    #[test]
    fn native_exact_companions_do_not_double_count_or_merge_other_sources() {
        let tool_id = "codex:shared-native-record:tool";
        let mcp_id = "codex:shared-native-record:mcp-call";
        let left = "harness.left";
        let right = "harness.right";
        let generic_id = format!("oc:{}", "a".repeat(64));
        let specialized_id = format!("oc:{}", "b".repeat(64));
        let operation = "c".repeat(64);
        let mut generic = row(left, &generic_id, "worker-a", 4, tool("shell", "failed"));
        let mut specialized = row(
            left,
            &specialized_id,
            "worker-a",
            4,
            ObservationKind::Check {
                category: "test".into(),
                result: "failed".into(),
            },
        );
        generic.identity.operation_id = Some(operation.clone());
        specialized.identity.operation_id = Some(operation);
        let snapshot = Snapshot {
            observations: vec![
                row(left, tool_id, "worker-a", 0, tool("mcp", "denied")),
                row(
                    left,
                    mcp_id,
                    "worker-a",
                    0,
                    ObservationKind::McpCall {
                        server: Some("broker".into()),
                        tool: Some("lookup".into()),
                        method: McpMethod::ToolsCall,
                        duration_ns: Some(1),
                        result: "denied".into(),
                    },
                ),
                row(
                    left,
                    "codex:another-record:tool",
                    "worker-a",
                    0,
                    tool("mcp", "denied"),
                ),
                row(left, tool_id, "worker-b", 0, tool("mcp", "denied")),
                row(right, tool_id, "worker-a", 0, tool("mcp", "denied")),
                generic,
                specialized,
            ],
            ..Snapshot::default()
        };
        let page = project(&snapshot);
        let all = page
            .groups
            .iter()
            .flat_map(|group| &group.occurrences)
            .collect::<Vec<_>>();
        assert_eq!(all.len(), 5);
        assert!(all.iter().any(|event| event.position.event_id == mcp_id));
        assert!(
            all.iter()
                .any(|event| event.position.event_id == specialized_id)
        );
        assert!(
            all.iter()
                .all(|event| event.position.event_id != generic_id)
        );
        assert!(
            all.iter()
                .filter(|event| event.position.event_id == tool_id)
                .all(|event| {
                    event.position.harness_id == right
                        || event.identity.worker_id.as_deref() == Some("worker-b")
                })
        );
    }

    #[test]
    fn exact_codex_check_supersedes_only_its_matching_tool_projection() {
        let source = "harness.codex.fixture";
        let page = project(&Snapshot {
            observations: vec![
                row(
                    source,
                    "codex:record:9:tool",
                    "worker-a",
                    2,
                    tool("shell", "failed"),
                ),
                row(
                    source,
                    "codex:record:10:tool",
                    "worker-a",
                    2,
                    tool("shell", "failed"),
                ),
                row(
                    source,
                    "codex:record:9:tool",
                    "worker-b",
                    1,
                    tool("shell", "denied"),
                ),
                row(
                    source,
                    "codex:record:9:check",
                    "worker-a",
                    2,
                    ObservationKind::Check {
                        category: "test".into(),
                        result: "failed".into(),
                    },
                ),
            ],
            ..Snapshot::default()
        });
        assert_eq!(page.groups.len(), 3);
        assert!(page.groups.iter().all(|group| group.occurrences.len() == 1));
        assert!(page.groups.iter().any(|group| {
            group.kind == "Check"
                && group.occurrences[0].position.event_id == "codex:record:9:check"
        }));
        assert!(page.groups.iter().any(|group| {
            group.severity == "error"
                && group.kind == "Tool"
                && group.occurrences[0].position.event_id == "codex:record:10:tool"
        }));
    }

    #[test]
    fn a_check_mints_source_only_for_its_exact_retained_main_command() {
        let main = |source, id, revision, kind| {
            let mut row = row(source, id, "worker", revision, kind);
            row.identity.worker_id = None;
            row
        };
        let source = "harness.codex.fixture";
        let tool_id = "codex:record:9:tool";
        let check_id = "codex:record:9:check";
        let check = ObservationKind::Check {
            category: "test".into(),
            result: "failed".into(),
        };
        let snapshot = Snapshot {
            history_snapshot_id: 88.into(),
            observations: vec![
                main(source, tool_id, 3, tool("shell", "failed")),
                main(source, check_id, 3, check.clone()),
                main(source, "codex:record:10:check", 5, check.clone()),
                main("harness.codex.sibling", check_id, 3, check.clone()),
                row(source, check_id, "foreign-worker", 3, check),
            ],
            ..Snapshot::default()
        };
        let page = super::project(&snapshot, |command, pinned| {
            assert_eq!(pinned, 88.into());
            assert_eq!(command.event_id, tool_id);
            assert_eq!(command.harness_id.as_str(), source);
            assert_eq!(command.revision, 3);
            assert!(command.identity.worker_id.is_none());
            Some(FindingSource::Command("opaque-main-command".into()))
        });
        let occurrences = page.groups.iter().flat_map(|group| &group.occurrences);
        let selected = occurrences
            .clone()
            .filter(|row| row.source.is_some())
            .collect::<Vec<_>>();
        assert_eq!(occurrences.count(), 4);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].position.event_id, check_id);
        assert_eq!(
            selected[0].source.as_ref(),
            Some(&FindingSource::CompanionCommand {
                reference: "opaque-main-command".into(),
                position: selected[0].related_signals[0].1.clone(),
            })
        );
    }

    #[test]
    fn reused_codex_operation_key_never_hides_a_different_record_or_its_command_route() {
        let source = "harness.codex.fixture";
        let mut command = row(
            source,
            "codex:record:9:tool",
            "main",
            3,
            tool("shell", "failed"),
        );
        command.identity.worker_id = None;
        let check = Observation {
            event_id: "codex:record:10:check".into(),
            kind: ObservationKind::Check {
                category: "test".into(),
                result: "failed".into(),
            },
            ..command.clone()
        };
        let page = super::project(
            &Snapshot {
                observations: vec![command.clone(), check.clone()],
                ..Snapshot::default()
            },
            |selected, _| {
                assert_eq!(selected, &command);
                Some(FindingSource::Command("exact-command".into()))
            },
        );
        let rows: Vec<_> = page
            .groups
            .iter()
            .flat_map(|group| &group.occurrences)
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.related_signals.is_empty()));
        for (observation, selector) in [
            (
                command,
                Some(FindingSource::Command("exact-command".into())),
            ),
            (check, None),
        ] {
            let selected = rows
                .iter()
                .find(|row| row.position.event_id == observation.event_id)
                .unwrap();
            assert_eq!(selected.source, selector);
        }
    }

    #[test]
    fn a_failed_span_mints_a_body_free_exact_telemetry_selection() {
        let trace_id = "11".repeat(16);
        let span_id = "33".repeat(8);
        let event_id = format!("otlp:{trace_id}:{span_id}");
        let mut span = row(
            "otlp.fixture",
            &event_id,
            "typed-worker",
            0,
            ObservationKind::TraceSpan(agenturm_kernel::TraceSpan {
                trace_id: trace_id.clone(),
                span_id: span_id.clone(),
                parent_span_id: None,
                target_source_id: Some("harness.codex.fixture".into()),
                target_operation_id: None,
                started_at_unix_ns: 8,
                status: TraceStatus::Error,
            }),
        );
        span.identity.operation_id = None;
        let mut rebound = span.clone();
        rebound.revision = 1;
        assert!(telemetry_source(&rebound, 8.into(), "one-history").is_none());
        rebound.revision = 0;
        rebound.event_id = "not-the-vault-receipt".into();
        assert!(telemetry_source(&rebound, 8.into(), "one-history").is_none());
        let mut other = span.clone();
        other.event_id = "successful-span".into();
        if let ObservationKind::TraceSpan(span) = &mut other.kind {
            span.status = TraceStatus::Ok;
        }
        assert!(telemetry_source(&other, 8.into(), "one-history").is_none());
        let page = super::project(
            &Snapshot {
                observations: vec![span, other],
                history_snapshot_id: 8.into(),
                ..Snapshot::default()
            },
            |row, snapshot| telemetry_source(row, snapshot, "one-history"),
        );
        assert_eq!(page.groups.len(), 1);
        let occurrence = &page.groups[0].occurrences[0];
        assert_eq!(occurrence.position.event_id, event_id);
        let Some(FindingSource::Telemetry(selection)) = &occurrence.source else {
            panic!("expected exact telemetry selection");
        };
        assert_eq!(selection.trace_id, trace_id);
        assert_eq!(selection.span_id, span_id);
        assert_eq!(
            selection.native_source_id.as_deref(),
            Some("harness.codex.fixture")
        );
        assert_eq!(selection.source_id.as_str(), "otlp.fixture");
        assert_eq!(selection.turn_id.as_deref(), Some("shared-turn"));
        assert_eq!(selection.worker_id.as_deref(), Some("typed-worker"));
        assert_eq!(selection.snapshot_id, 8.into());
        assert_eq!(selection.history_identity, "one-history");
    }

    #[test]
    fn review_interruptions_and_request_events_keep_exact_recorded_scope() {
        let review_source = format!("review.codex.{}", "1".repeat(64));
        let review = |event_id: &str, state: &str| {
            Observation {
            harness_id: ExtensionId::parse(&review_source).unwrap(),
            event_id: event_id.into(),
            revision: 3,
            identity: ObservationIdentity::source(),
            observed_at_unix_ns: 12,
            kind: serde_json::from_value(json!({
                "kind":"internal_review","state":state,"session_id":"review-thread",
                "turn_id":"review-turn","worker_id":"review-worker","parent_session_id":"parent-thread",
            })).unwrap(),
        }
        };
        let request = |source, request_kind| {
            row(
                source,
                &format!("{request_kind}-event"),
                "exact-worker",
                2,
                serde_json::from_value(json!({"kind":"native_request","request_id":"a".repeat(64),
                "state":"requested","request_kind":request_kind}))
                .unwrap(),
            )
        };
        let page = project(&Snapshot {
            history_snapshot_id: 42.into(),
            observations: vec![
                review("interrupted-review", "interrupted"),
                review("ordinary-completion", "completed"),
                request("harness.codex.one", "approval"),
                request("harness.codex.two", "approval"),
                request("harness.codex.one", "user_input"),
            ],
            ..Snapshot::default()
        });
        assert_eq!(page.groups.len(), 4);
        let review = page
            .groups
            .iter()
            .find(|group| group.kind == "Review")
            .unwrap();
        assert_eq!(review.source_id.as_str(), review_source);
        assert_eq!(review.signal, "Internal review interrupted");
        assert_eq!(review.severity, "warning");
        let event = &review.occurrences[0];
        assert_eq!(event.position.event_id, "interrupted-review");
        assert_eq!(event.position.revision, 3);
        assert_eq!(event.identity, ObservationIdentity::source());
        assert_eq!(
            event.details,
            [
                metric("Review thread", "review-thread"),
                metric("Review turn", "review-turn"),
                metric("Review worker", "review-worker"),
                metric("Parent thread", "parent-thread")
            ]
        );
        let requests = page
            .groups
            .iter()
            .filter(|group| group.kind == "Request")
            .collect::<Vec<_>>();
        assert_eq!(
            requests
                .iter()
                .filter(|group| group.signal == "Approval requested")
                .count(),
            2
        );
        assert_eq!(
            requests
                .iter()
                .filter(|group| group.signal == "User input requested")
                .count(),
            1
        );
        for group in requests {
            let [event] = group.occurrences.as_slice() else {
                panic!("source request group changed")
            };
            assert_eq!(event.position.harness_id, group.source_id.as_str());
            assert_eq!(
                event.position.event_id,
                match group.signal.as_str() {
                    "Approval requested" => "approval-event",
                    "User input requested" => "user_input-event",
                    _ => panic!("unexpected request kind"),
                }
            );
            assert_eq!(event.position.revision, 2);
            assert_eq!(event.position.snapshot_id, 42.into());
            assert_eq!(event.identity.worker_id.as_deref(), Some("exact-worker"));
        }
    }

    #[test]
    fn availability_uses_typed_evidence_and_reader_capability_only() {
        let snapshot = 71.into();
        let check = row(
            "harness.pi.fixture",
            "pi:fixture:check",
            "worker-a",
            0,
            ObservationKind::Check {
                category: "test".into(),
                result: "failed".into(),
            },
        );
        let evidence = resolve_evidence(
            &check,
            snapshot,
            FindingCaptureAccess::Allowed,
            Some("history"),
            |_, _| panic!("check has no command route"),
        );
        assert_eq!(evidence.source, None);
        assert_eq!(
            evidence.availability,
            FindingAvailability::RecordedMetadataOnly
        );

        let lifecycle = row(
            "harness.pi.fixture",
            "pi:fixture:lifecycle",
            "worker-a",
            0,
            ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: Some("pi_stop_error".into()),
            },
        );
        assert_eq!(
            resolve_evidence(
                &lifecycle,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::RecordedMetadataOnly
        );

        let mcp = row(
            "harness.claude.fixture",
            "claude:fixture:mcp",
            "worker-a",
            0,
            ObservationKind::McpCall {
                server: Some("github".into()),
                tool: Some("search_code".into()),
                method: agenturm_kernel::McpMethod::ToolsCall,
                duration_ns: None,
                result: "failed".into(),
            },
        );
        assert_eq!(
            resolve_evidence(
                &mcp,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::Unsupported
        );

        let shell = row(
            "harness.codex.fixture",
            "codex:fixture:tool",
            "worker-a",
            0,
            tool("shell", "failed"),
        );
        for (outcome, expected) in [
            (
                CommandReferenceOutcome::Unsupported,
                FindingAvailability::Unsupported,
            ),
            (
                CommandReferenceOutcome::Unavailable,
                FindingAvailability::Unavailable,
            ),
            (
                CommandReferenceOutcome::SourceUnavailable,
                FindingAvailability::SourceUnavailable,
            ),
        ] {
            let evidence = resolve_evidence(
                &shell,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                move |_, _| outcome.clone(),
            );
            assert_eq!(evidence.source, None);
            assert_eq!(evidence.availability, expected);
        }
        let available = resolve_evidence(
            &shell,
            snapshot,
            FindingCaptureAccess::Allowed,
            Some("history"),
            |_, _| CommandReferenceOutcome::Available("opaque".into()),
        );
        assert_eq!(
            available.source,
            Some(FindingSource::Command("opaque".into()))
        );
        assert_eq!(available.availability, FindingAvailability::Available);

        for (access, expected) in [
            (
                FindingCaptureAccess::RecordedMetadataOnly,
                FindingAvailability::RecordedMetadataOnly,
            ),
            (
                FindingCaptureAccess::Unavailable,
                FindingAvailability::Unavailable,
            ),
        ] {
            let evidence = resolve_evidence(&shell, snapshot, access, Some("history"), |_, _| {
                panic!("denied access must not call the source reader")
            });
            assert_eq!(evidence.source, None);
            assert_eq!(evidence.availability, expected);
        }

        let mut span = row(
            "otlp.fixture",
            &format!("otlp:{}:{}", "a".repeat(32), "b".repeat(16)),
            "worker-a",
            0,
            ObservationKind::TraceSpan(agenturm_kernel::TraceSpan {
                trace_id: "a".repeat(32),
                span_id: "b".repeat(16),
                parent_span_id: None,
                target_source_id: None,
                target_operation_id: None,
                started_at_unix_ns: 1,
                status: TraceStatus::Error,
            }),
        );
        span.identity.operation_id = None;
        assert_eq!(
            resolve_evidence(
                &span,
                snapshot,
                FindingCaptureAccess::Allowed,
                None,
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::SourceUnavailable
        );
        let mut unbound_span = span.clone();
        unbound_span.identity.session_id = None;
        assert_eq!(
            resolve_evidence(
                &unbound_span,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::Unavailable
        );
        let mut corrected_span = span.clone();
        corrected_span.revision = 1;
        assert_eq!(
            resolve_evidence(
                &corrected_span,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::Unavailable
        );
        let mut operation_span = span.clone();
        operation_span.identity.operation_id = Some("op".into());
        assert_eq!(
            resolve_evidence(
                &operation_span,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::Unavailable
        );
        assert_eq!(
            resolve_evidence(
                &span,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::Available
        );

        let mut log = row(
            "otlp.fixture",
            &format!("otlp-error-log:{}", "c".repeat(64)),
            "worker-a",
            0,
            ObservationKind::OtlpErrorLog(agenturm_kernel::telemetry_summary::OtlpErrorLog {
                severity_number: 17,
                source_time_unix_ns: None,
                observed_time_unix_ns: None,
                trace_id: None,
                span_id: None,
                target_source_id: None,
            }),
        );
        log.identity.operation_id = None;
        log.observed_at_unix_ns = 0;
        assert_eq!(
            resolve_evidence(
                &log,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::Available
        );
        log.revision = 1;
        assert_eq!(
            resolve_evidence(
                &log,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::Unavailable
        );
        log.revision = 0;
        log.identity.operation_id = Some("op".into());
        assert_eq!(
            resolve_evidence(
                &log,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::Unavailable
        );

        let activity = row(
            "otlp.fixture",
            "otlp-log:fixture",
            "worker-a",
            0,
            ObservationKind::OtlpActivityLog(agenturm_kernel::telemetry_summary::OtlpActivityLog {
                reported_error: true,
                target_source_id: None,
                usage: None,
                cost: None,
            }),
        );
        assert_eq!(
            resolve_evidence(
                &activity,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::RecordedMetadataOnly
        );

        let fallback = row(
            "harness.codex.fixture",
            "message",
            "worker-a",
            0,
            ObservationKind::Message {
                role: "user".into(),
            },
        );
        assert_eq!(
            resolve_evidence(
                &fallback,
                snapshot,
                FindingCaptureAccess::Allowed,
                Some("history"),
                |_, _| unreachable!(),
            )
            .availability,
            FindingAvailability::Unavailable
        );
    }

    #[test]
    fn evaluation_findings_separate_mismatched_detail_pins_from_missing_capture() {
        use agenturm_kernel::TraceStatus;
        use agenturm_store::{EvalOutcome, EvalPage, RetainedEvalOutcome};
        let trace_id = "a".repeat(32);
        let span = row(
            "otlp.fixture",
            &format!("otlp:{trace_id}:{}", "b".repeat(16)),
            "worker-a",
            0,
            ObservationKind::TraceSpan(agenturm_kernel::TraceSpan {
                trace_id: trace_id.clone(),
                span_id: "b".repeat(16),
                parent_span_id: None,
                target_source_id: None,
                target_operation_id: None,
                started_at_unix_ns: 1,
                status: TraceStatus::Ok,
            }),
        );
        let snapshot = Snapshot {
            observations: vec![span],
            history_snapshot_id: 19.into(),
            ..Snapshot::default()
        };
        let read = |_source: &ExtensionId, _query: &SelectedEvalQuery| {
            Ok(Some(SelectedEvalPage {
                current_revision: Some(1),
                page: EvalPage {
                    outcomes: vec![RetainedEvalOutcome {
                        trace_source_id: ExtensionId::parse("otlp.fixture").unwrap(),
                        revision: 1,
                        outcome: EvalOutcome {
                            trace_id: trace_id.clone(),
                            passed: false,
                            task_id: None,
                            provider_model: None,
                            scores: Vec::new(),
                        },
                        detail_selection: None,
                    }],
                    next_trace_id: None,
                    next_before_revision: None,
                },
            }))
        };
        let mut page = project(&snapshot);
        include_failed_evaluations(
            &mut page,
            &snapshot,
            FindingCaptureAccess::RecordedMetadataOnly,
            true,
            read,
        );
        assert_eq!(
            page.groups[0].occurrences[0].availability,
            FindingAvailability::RecordedMetadataOnly
        );
        let mut page = project(&snapshot);
        include_failed_evaluations(
            &mut page,
            &snapshot,
            FindingCaptureAccess::Allowed,
            true,
            read,
        );
        assert_eq!(
            page.groups[0].occurrences[0].availability,
            FindingAvailability::NotCaptured
        );
        let mut page = project(&snapshot);
        include_failed_evaluations(
            &mut page,
            &snapshot,
            FindingCaptureAccess::Allowed,
            false,
            read,
        );
        assert_eq!(
            page.groups[0].occurrences[0].availability,
            FindingAvailability::SourceUnavailable
        );
        let check_detail = |detail: agenturm_store::EvalDetailSelection,
                            expected: FindingAvailability| {
            let expected_trace = trace_id.clone();
            let read = |_source: &ExtensionId, _query: &SelectedEvalQuery| {
                Ok(Some(SelectedEvalPage {
                    current_revision: Some(1),
                    page: EvalPage {
                        outcomes: vec![RetainedEvalOutcome {
                            trace_source_id: ExtensionId::parse("otlp.fixture").unwrap(),
                            revision: 1,
                            outcome: EvalOutcome {
                                trace_id: expected_trace.clone(),
                                passed: false,
                                task_id: None,
                                provider_model: None,
                                scores: Vec::new(),
                            },
                            detail_selection: Some(detail.clone()),
                        }],
                        next_trace_id: None,
                        next_before_revision: None,
                    },
                }))
            };
            let mut page = project(&snapshot);
            include_failed_evaluations(
                &mut page,
                &snapshot,
                FindingCaptureAccess::Allowed,
                true,
                read,
            );
            let occurrence = &page.groups[0].occurrences[0];
            assert_eq!(
                occurrence.source.is_some(),
                expected == FindingAvailability::Available
            );
            assert_eq!(occurrence.availability, expected);
        };
        let detail = agenturm_store::EvalDetailSelection {
            trace_source_id: ExtensionId::parse("otlp.fixture").unwrap(),
            trace_id: trace_id.clone(),
            revision: 1,
            receipt_id: "d".repeat(32),
            snapshot_id: 19.into(),
        };
        check_detail(detail.clone(), FindingAvailability::Available);
        check_detail(
            agenturm_store::EvalDetailSelection {
                revision: 2,
                ..detail.clone()
            },
            FindingAvailability::Unavailable,
        );
        check_detail(
            agenturm_store::EvalDetailSelection {
                snapshot_id: 18.into(),
                ..detail.clone()
            },
            FindingAvailability::Unavailable,
        );
        check_detail(
            agenturm_store::EvalDetailSelection {
                snapshot_id: ReadSnapshot::new(
                    19,
                    Some("0123456789abcdef0123456789abcdef".parse().unwrap()),
                ),
                ..detail.clone()
            },
            FindingAvailability::Unavailable,
        );
        check_detail(
            agenturm_store::EvalDetailSelection {
                trace_source_id: ExtensionId::parse("otlp.other").unwrap(),
                ..detail
            },
            FindingAvailability::Unavailable,
        );
    }
}
