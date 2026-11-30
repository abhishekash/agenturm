use std::collections::BTreeMap;

use agenturm_kernel::{MetricRow, Observation, ObservationKind};

use super::{describe_observation, metric, observation_order, timestamp, turn_end};

pub(crate) struct Review {
    pub summary: String,
    pub entries: Vec<ReviewEntry>,
    pub selected: Option<usize>,
}

pub(crate) struct ReviewEntry {
    pub event_id: String,
    pub revision: u32,
    pub kind: &'static str,
    pub label: String,
    pub metadata: Vec<MetricRow>,
}

/// The caller supplies admitted observations for one exact turn and its owner.
pub(crate) fn project(evidence: &[&Observation], partial: bool) -> Review {
    let mut latest = BTreeMap::new();
    for &row in evidence {
        let current = latest
            .entry((&row.harness_id, row.event_id.as_str()))
            .or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }
    let mut ordered: Vec<_> = latest.into_values().collect();
    ordered.sort_unstable_by_key(|&row| observation_order(row));

    let mut entries = Vec::new();
    let mut failures = BTreeMap::<_, Vec<&Observation>>::new();
    let (mut latest_check, mut latest_pass, mut latest_edit, mut terminal) =
        (None, None, None, None);
    let mut edits = Vec::new();
    for row in ordered {
        let index = entries.len();
        match &row.kind {
            ObservationKind::Check { category, result } => {
                latest_check = Some((index, category.as_str(), result.as_str()));
                let pending = failures.entry(category.as_str()).or_default();
                match result.as_str() {
                    "failed" => pending.push(row),
                    "passed" => {
                        latest_pass = Some((row.observed_at_unix_ns, category.as_str()));
                        resolve_retry(row, pending);
                    }
                    _ => {}
                }
            }
            ObservationKind::FileChange(change) => {
                latest_edit = Some(index);
                edits.push((row.observed_at_unix_ns, u32::from(change.files)));
            }
            ObservationKind::FileEdit(edit) => {
                latest_edit = Some(index);
                let count = [edit.added, edit.updated, edit.deleted, edit.moved]
                    .into_iter()
                    .map(u32::from)
                    .sum();
                edits.push((row.observed_at_unix_ns, count));
            }
            ObservationKind::Lifecycle { .. } if turn_end(row).is_some() => {
                terminal = turn_end(row).map(|(_, state, reason)| (index, state, reason));
            }
            ObservationKind::PullRequestRaised { .. }
            | ObservationKind::Tool { .. }
            | ObservationKind::McpCall { .. } => {}
            ObservationKind::Diagnostic { severity, .. } if severity == "error" => {}
            _ => continue,
        }
        let (kind, label) = describe_observation(&row.kind);
        entries.push(ReviewEntry {
            event_id: row.event_id.clone(),
            revision: row.revision,
            kind,
            metadata: vec![
                metric(kind, label.clone()),
                metric("Recorded at", timestamp(row)),
            ],
            label,
        });
    }

    let after_pass = latest_pass.and_then(|(passed_at, category)| {
        let later = &edits[edits.partition_point(|&(edited_at, _)| edited_at <= passed_at)..];
        (!later.is_empty()).then_some((later, category))
    });
    let mut remaining_failures = failures.values().map(Vec::len).sum::<usize>();
    // The reported turn outcome is a separate detail, never a check result.
    let mut summary = if let Some((later, category)) = after_pass {
        format!("{} after the {category} passed", changes(later))
    } else if let Some((_, category, result)) = latest_check {
        match result {
            "failed" => {
                remaining_failures -= 1; // Already named in the summary.
                format!("{category} failed")
            }
            "passed" => format!("{category} passed"),
            _ => format!("{category} result unknown"),
        }
    } else if edits.is_empty() {
        "No check recorded".into()
    } else {
        format!("{} · no check recorded", changes(&edits))
    };
    if let Some((_, state, reason)) = terminal {
        let prefix = match state {
            "failed" => Some("Turn failed"),
            "interrupted" => Some("Turn interrupted"),
            "completed" if latest_check.is_none() && edits.is_empty() => Some("Turn completed"),
            _ => None,
        };
        if state == "failed"
            && let Some(failure) =
                reason.and_then(agenturm_kernel::provider_failure::ProviderHttpFailure::from_reason)
        {
            summary = format!("{failure} · {summary}");
        } else if let Some(prefix) = prefix {
            summary = format!("{prefix} · {summary}");
        }
    }
    if remaining_failures != 0 {
        let noun = if remaining_failures == 1 {
            "check"
        } else {
            "checks"
        };
        summary.push_str(&format!(" · {remaining_failures} failed {noun}"));
    }
    if partial {
        summary.push_str(" · partial evidence");
    }
    let selected = if after_pass.is_some() {
        latest_edit
    } else {
        latest_edit.max(latest_check.map(|(index, _, _)| index))
    }
    .or(terminal.map(|(index, ..)| index))
    .or_else(|| entries.len().checked_sub(1));

    Review {
        summary,
        entries,
        selected,
    }
}

fn changes(edits: &[(u64, u32)]) -> String {
    match edits {
        [(_, 1)] => "1 file edit recorded".into(),
        [(_, count)] => format!("{count} file edits recorded"),
        // The same private path can be present in more than one record.
        _ => format!("{} file edit records", edits.len()),
    }
}

fn resolve_retry(pass: &Observation, failures: &mut Vec<&Observation>) {
    let later = |failure: &Observation| failure.observed_at_unix_ns < pass.observed_at_unix_ns;
    if let Some(operation) = pass.identity.operation_id.as_deref() {
        let before = failures.len();
        failures.retain(|failure| {
            !(later(failure) && failure.identity.operation_id.as_deref() == Some(operation))
        });
        if failures.len() != before {
            return;
        }
    }
    // A generic category does not prove two operation IDs are related.
    // With no operation IDs, use only the single unambiguous prior failure
    // for this summary; the detail retains both original observations.
    if let [failure] = failures.as_slice()
        && later(failure)
        && pass.identity.operation_id.is_none()
        && failure.identity.operation_id.is_none()
    {
        failures.clear();
    }
}

#[cfg(test)]
mod tests;
