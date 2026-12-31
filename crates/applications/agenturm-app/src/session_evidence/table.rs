use super::{
    TraceOwnerContext, describe_observation, duration_millis, metric, progress_description,
    timestamp, timestamp_at,
};
use agenturm_kernel::{MetricRow, Observation, ObservationKind, TraceSpan, TraceStatus};
use agenturm_ui::{EvidenceRow, EvidenceSpec, EvidenceTable, TraceOperationTarget};
use std::collections::{BTreeSet, HashMap};

pub(super) const FINDINGS: EvidenceSpec = EvidenceSpec {
    title: "Findings",
    inspector: "Evidence inspector",
    columns: &[("Severity", 2), ("Finding", 5), ("Last seen", 3)],
    empty: "No recorded diagnostics on this page.",
};

pub(super) const USAGE: EvidenceSpec = EvidenceSpec {
    title: "Usage",
    inspector: "Metric inspector",
    columns: &[
        ("Instrument", 3),
        ("Source", 3),
        ("Reported value", 5),
        ("Unit", 2),
    ],
    empty: "No reported usage on this page.",
};

pub(super) const TRACES: EvidenceSpec = EvidenceSpec {
    title: "Traces",
    inspector: "Execution tree",
    columns: &[
        ("Result", 3),
        ("Started", 5),
        ("Duration", 3),
        ("Spans", 2),
    ],
    empty: "No trace evidence on this page.",
};

pub(super) fn findings(evidence: &[&Observation]) -> EvidenceTable {
    FINDINGS.table(
        evidence
            .iter()
            .filter_map(|row| {
                let ObservationKind::Diagnostic { code, severity } = &row.kind else {
                    return None;
                };
                let time = timestamp(row);
                let mut details = vec![
                    metric("Severity", severity),
                    metric("Diagnostic", code),
                    metric("Time", &time),
                ];
                details.extend(identity(row));
                Some(EvidenceRow {
                    cells: vec![severity.clone(), code.clone(), clock(row)],
                    details,
                })
            })
            .collect(),
    )
}

pub(super) fn usage(evidence: &[&Observation]) -> EvidenceTable {
    USAGE.table(
        evidence
            .iter()
            .filter_map(|row| {
                let unit = match &row.kind {
                    ObservationKind::Usage { .. } | ObservationKind::SpanTokenUsage(_) => "tokens",
                    ObservationKind::CreditUsage { .. } => "credits",
                    ObservationKind::ReportedCost(cost) => cost.currency.as_str(),
                    _ => return None,
                };
                let (instrument, value) = describe_observation(row);
                let value = if value.is_empty() {
                    "Unavailable".into()
                } else {
                    value
                };
                let mut details = vec![metric(instrument, &value), metric("Unit", unit)];
                details.extend(identity(row));
                details.push(metric("Time", timestamp(row)));
                Some(EvidenceRow {
                    cells: vec![
                        instrument.into(),
                        row.harness_id.as_str().into(),
                        value,
                        unit.into(),
                    ],
                    details,
                })
            })
            .collect(),
    )
}

fn clock(row: &Observation) -> String {
    let nanos = row.observed_at_unix_ns;
    if nanos == 0 && matches!(row.kind, ObservationKind::Diagnostic { .. }) {
        return "Unknown".into();
    }
    #[cfg(target_os = "linux")]
    if let Ok(time) = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(nanos)) {
        return format!(
            "{:02}:{:02}:{:02}Z",
            time.hour(),
            time.minute(),
            time.second()
        );
    }
    format!("Unix {}", nanos / 1_000_000_000)
}

fn identity(row: &Observation) -> impl Iterator<Item = MetricRow> + '_ {
    let mut rows = vec![metric("Source", row.harness_id.as_str())];
    if let Some(session) = row.identity.session_id.as_deref() {
        rows.push(metric("Session", session));
    }
    if let Some(turn) = row.identity.turn_id.as_deref() {
        rows.push(metric("Turn", turn));
    }
    if let Some(worker) = row.identity.worker_id.as_deref() {
        let label = if matches!(
            row.kind,
            ObservationKind::WorkerSpawn(_) | ObservationKind::WorkerLaunch(_)
        ) {
            "Parent worker"
        } else {
            "Worker"
        };
        rows.push(metric(label, worker));
    }
    if let Some(operation) = row.identity.operation_id.as_deref() {
        rows.push(metric("Operation", operation));
    }
    rows.push(metric("Event", row.event_id.as_str()));
    rows.push(metric("Revision", row.revision.to_string()));
    rows.into_iter()
}

pub(super) fn trace(
    source: &str,
    session: &str,
    trace: &str,
    evidence: &super::TraceEvidence<'_>,
    owner: Option<&TraceOwnerContext>,
    runtime_fallback: &str,
) -> (EvidenceRow, Vec<TraceOperationTarget>, Vec<MetricRow>) {
    let mut root_spans = evidence
        .spans
        .iter()
        .filter(|(_, span)| span.parent_span_id.is_none());
    let root = match (root_spans.next(), root_spans.next()) {
        (Some(&(row, span)), None) => Some((row, span)),
        _ => None,
    };
    let status = root.map_or("Unknown", |(_, span)| span.status.as_str());
    let tokens = root.and_then(|(row, root)| {
        let mut matches = evidence.usage.iter().filter(|(usage_row, usage)| {
            usage.span.span_id == root.span_id
                && usage.target_source_id == root.target_source_id
                && usage_row.identity.turn_id == row.identity.turn_id
                && usage_row.identity.worker_id == row.identity.worker_id
        });
        match (matches.next(), matches.next()) {
            (Some((_, usage)), None) => Some((usage.input_tokens, usage.output_tokens)),
            _ => None,
        }
    });
    let tokens = tokens
        .filter(|(input, output)| input.is_some() || output.is_some())
        .map_or_else(
            || "Unavailable".into(),
            |(input, output)| format!("{} / {}", token_count(input), token_count(output)),
        );
    let count = evidence.spans.len().to_string();
    let duration_ns = trace_wall_duration_ns(&evidence.spans);
    let duration = duration_ns.map_or_else(|| "—".into(), duration_millis);
    let runtime = owner
        .and_then(|owner| owner.runtime.as_deref())
        .map(str::trim)
        .filter(|runtime| !runtime.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| runtime_fallback.to_owned());
    let worker = evidence
        .spans
        .iter()
        .any(|(row, _)| row.identity.worker_id.is_some())
        || evidence
            .progress
            .values()
            .any(|(row, _)| row.identity.worker_id.is_some())
        || evidence
            .usage
            .iter()
            .any(|(row, _)| row.identity.worker_id.is_some());
    let owner_label = owner
        .and_then(|owner| owner.owner.as_deref())
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{runtime} {}", if worker { "worker" } else { "session" }));
    let started_ns = root
        .map(|(_, span)| span.started_at_unix_ns)
        .or_else(|| {
            evidence
                .progress
                .values()
                .map(|(row, _)| row.observed_at_unix_ns)
                .min()
        })
        .unwrap_or(0);
    let mut details = Vec::new();
    if let Some(task) = owner
        .and_then(|owner| owner.task.as_deref())
        .map(str::trim)
        .filter(|task| !task.is_empty())
    {
        details.push(metric("Task", task));
    }
    details.push(metric("Owner", owner_label));
    details.push(metric("Runtime", runtime));
    if let Some((row, span)) = root {
        let duration = row
            .observed_at_unix_ns
            .saturating_sub(span.started_at_unix_ns);
        details.push(metric(
            "Root span",
            format!(
                "Started {} · {status} · {}",
                timestamp_at(span.started_at_unix_ns),
                duration_millis(duration)
            ),
        ));
    }
    details.push(metric(
        "On this page",
        format!("root {status} · {count} span rows"),
    ));
    details.push(metric("Root tokens in / out", &tokens));
    details.extend(evidence.progress.values().map(|(row, progress)| {
        metric(
            "Latest progress on page",
            format!("{} · {}", timestamp(row), progress_description(progress)),
        )
    }));
    details.extend(trace_span_tree(&evidence.spans));
    let mut references = vec![
        metric("Trace", trace),
        metric("Source", source),
        metric("Session", session),
    ];
    let mut turns = BTreeSet::new();
    let mut workers = BTreeSet::new();
    let mut operations = BTreeSet::new();
    let mut progress_targets = BTreeSet::new();
    for row in evidence
        .spans
        .iter()
        .map(|(row, _)| *row)
        .chain(evidence.progress.values().map(|(row, _)| *row))
        .chain(evidence.usage.iter().map(|(row, _)| *row))
    {
        if let Some(turn) = row.identity.turn_id.as_deref() {
            turns.insert(turn);
        }
        if let Some(worker) = row.identity.worker_id.as_deref() {
            workers.insert(worker);
        }
    }
    for (_, span) in &evidence.spans {
        if let Some(operation) = span.target_operation_id.as_deref() {
            operations.insert(operation);
        }
    }
    for (_, progress) in evidence.progress.values() {
        if let Some(target) = progress.target_source_id.as_deref() {
            progress_targets.insert(target);
        }
    }
    references.extend(turns.into_iter().map(|turn| metric("Turn", turn)));
    references.extend(workers.into_iter().map(|worker| metric("Worker", worker)));
    references.extend(
        operations
            .into_iter()
            .map(|operation| metric("Operation", operation)),
    );
    references.extend(
        progress_targets
            .into_iter()
            .map(|target| metric("Progress target", target)),
    );
    if let Some((row, _)) = root {
        references.push(metric(
            "Observed Unix ns",
            row.observed_at_unix_ns.to_string(),
        ));
    }
    for (_, span) in &evidence.spans {
        let mut parts = vec![span.span_id.clone()];
        if let Some(parent) = span.parent_span_id.as_deref() {
            parts.push(format!("parent {parent}"));
        }
        if let Some(target) = span.target_source_id.as_deref() {
            parts.push(format!("target {target}"));
        }
        if let Some(operation) = span.target_operation_id.as_deref() {
            parts.push(format!("linked operation {operation}"));
        }
        references.push(metric("Span", parts.join(" · ")));
    }
    let mut targets = Vec::new();
    for (row, span) in &evidence.spans {
        if let (Some(source_id), Some(session_id), Some(operation_id)) = (
            span.target_source_id.clone(),
            row.identity.session_id.clone(),
            span.target_operation_id.clone(),
        ) {
            let target = TraceOperationTarget {
                trace_id: span.trace_id.clone(),
                span_id: span.span_id.clone(),
                source_id,
                session_id,
                worker_id: row.identity.worker_id.clone(),
                turn_id: row.identity.turn_id.clone(),
                operation_id,
            };
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    }
    (
        EvidenceRow {
            cells: vec![
                status.into(),
                clock_at(started_ns),
                duration,
                count,
            ],
            details,
        },
        targets,
        references,
    )
}

pub(super) fn trace_wall_duration_ns(spans: &[(&Observation, &TraceSpan)]) -> Option<u64> {
    let first = spans.first()?;
    let mut start = first.1.started_at_unix_ns;
    let mut end = first.0.observed_at_unix_ns;
    for (row, span) in spans.iter().skip(1) {
        start = start.min(span.started_at_unix_ns);
        end = end.max(row.observed_at_unix_ns);
    }
    Some(end.saturating_sub(start))
}

fn token_count(value: Option<u64>) -> String {
    value.map_or_else(|| "—".into(), |value| value.to_string())
}

fn trace_span_tree(spans: &[(&Observation, &TraceSpan)]) -> Vec<MetricRow> {
    let mut by_id = HashMap::with_capacity(spans.len());
    for (index, (_, span)) in spans.iter().enumerate() {
        // Trace/span IDs are producer-owned. Keep the first deterministic row
        // as the parent target if malformed input repeats an ID in one page.
        by_id.entry(span.span_id.as_str()).or_insert(index);
    }

    let mut children = vec![Vec::new(); spans.len()];
    let mut roots = Vec::new();
    let mut detached = Vec::new();
    for (index, (_, span)) in spans.iter().enumerate() {
        match span.parent_span_id.as_deref() {
            None => roots.push(index),
            Some(parent) => match by_id.get(parent).copied() {
                Some(parent_index) if parent_index != index => children[parent_index].push(index),
                // A parent outside this bounded page is shown as detached. It
                // is not safe to imply that the missing parent never existed.
                _ => detached.push(index),
            },
        }
    }

    let error_first = |left: &usize, right: &usize| {
        let left_span = spans[*left].1;
        let right_span = spans[*right].1;
        let left_error = left_span.status == TraceStatus::Error;
        let right_error = right_span.status == TraceStatus::Error;
        right_error
            .cmp(&left_error)
            .then_with(|| {
                let left_duration = spans[*left]
                    .0
                    .observed_at_unix_ns
                    .saturating_sub(left_span.started_at_unix_ns);
                let right_duration = spans[*right]
                    .0
                    .observed_at_unix_ns
                    .saturating_sub(right_span.started_at_unix_ns);
                right_duration.cmp(&left_duration)
            })
            .then_with(|| left.cmp(right))
    };
    roots.sort_by(error_first);
    for children in &mut children {
        children.sort_by(error_first);
    }
    let mut rows = Vec::with_capacity(spans.len());
    let mut visited = vec![false; spans.len()];
    let mut stack: Vec<_> = roots
        .iter()
        .rev()
        .map(|index| (*index, 0usize, false))
        .collect();
    while let Some((index, depth, is_detached)) = stack.pop() {
        if visited[index] {
            continue;
        }
        visited[index] = true;
        let (row, span) = spans[index];
        let label = if is_detached {
            "Detached span · parent not on this page".to_owned()
        } else if depth == 0 {
            "Span".to_owned()
        } else {
            format!("{}↳ Span", "  ".repeat(depth))
        };
        rows.push(span_detail(row, span, &label));
        for child in children[index].iter().rev() {
            stack.push((*child, depth.saturating_add(1), false));
        }
    }

    // Parent cycles and rows whose parent was omitted by page bounds remain
    // visible as detached evidence rather than disappearing or looping.
    let remaining: Vec<_> = (0..spans.len()).filter(|index| !visited[*index]).collect();
    for index in detached.into_iter().chain(remaining) {
        if visited[index] {
            continue;
        }
        let mut pending = vec![(index, true)];
        while let Some((current, is_detached)) = pending.pop() {
            if visited[current] {
                continue;
            }
            visited[current] = true;
            let (row, span) = spans[current];
            let label = if is_detached {
                "Detached span · parent not on this page".to_owned()
            } else {
                "  ↳ Span".to_owned()
            };
            rows.push(span_detail(row, span, &label));
            for child in children[current].iter().rev() {
                pending.push((*child, false));
            }
        }
    }
    rows
}

fn span_detail(row: &Observation, span: &TraceSpan, label: &str) -> MetricRow {
    let status = span.status.as_str();
    let started = timestamp_at(span.started_at_unix_ns);
    let duration = duration_millis(
        row.observed_at_unix_ns
            .saturating_sub(span.started_at_unix_ns),
    );
    metric(label, format!("Started {started} · {status} · {duration}"))
}

fn clock_at(nanos: u64) -> String {
    if nanos == 0 {
        return "Unknown".into();
    }
    #[cfg(target_os = "linux")]
    if let Ok(time) = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(nanos)) {
        return format!(
            "{:02}:{:02}:{:02}Z",
            time.hour(),
            time.minute(),
            time.second()
        );
    }
    timestamp_at(nanos)
}
