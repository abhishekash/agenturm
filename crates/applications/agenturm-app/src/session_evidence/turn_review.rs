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

/// Resolve corrections before establishing a recorded order within the supplied scope.
pub(super) fn chronological<'a>(evidence: &[&'a Observation]) -> Vec<&'a Observation> {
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
    ordered
}

/// The caller supplies admitted observations for one exact turn and its owner.
pub(crate) fn project(evidence: &[&Observation], partial: bool) -> Review {
    let mut entries = Vec::new();
    let mut failures = BTreeMap::<_, Vec<&Observation>>::new();
    let (mut latest_check, mut latest_edit, mut terminal) = (None, None, None);
    for row in chronological(evidence) {
        let index = entries.len();
        match &row.kind {
            ObservationKind::Check { category, result } => {
                latest_check = Some((
                    index,
                    row.observed_at_unix_ns,
                    category.as_str(),
                    result.as_str(),
                ));
                let pending = failures.entry(category.as_str()).or_default();
                match result.as_str() {
                    "failed" => pending.push(row),
                    "passed" => resolve_retry(row, pending),
                    _ => {}
                }
            }
            ObservationKind::FileChange(_) | ObservationKind::FileEdit(_) => {
                latest_edit = Some((index, row.observed_at_unix_ns));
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
        let (kind, label) = describe_review_observation(row);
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

    let timing = latest_edit
        .map(|(_, at)| CheckTiming::after_change(latest_check.map(|(_, at, ..)| at), at));
    let mut remaining_failures = failures.values().map(Vec::len).sum::<usize>();
    // The reported turn outcome is a separate detail, never a check result.
    let mut summary = match (timing, latest_check) {
        (Some(CheckTiming::NoLaterCheck), Some((_, _, category, "passed"))) => {
            format!("Reported change after the {category} passed")
        }
        (_, Some((_, _, category, "failed"))) => {
            remaining_failures -= 1; // Already named in the summary.
            format!("{category} failed")
        }
        (_, Some((_, _, category, "passed"))) => format!("{category} passed"),
        (_, Some((_, _, category, _))) => format!("{category} result unknown"),
        (Some(CheckTiming::NoCheck), None) => String::new(),
        _ => "No check recorded".into(),
    };
    if let Some(note) = timing.and_then(|timing| timing.note(partial)) {
        if !summary.is_empty() {
            summary.push_str(" · ");
        }
        summary.push_str(note);
    }
    if let Some((_, state, reason)) = terminal {
        let prefix = match state {
            "failed" => Some("Turn failed"),
            "interrupted" => Some("Turn interrupted"),
            "completed" if latest_check.is_none() && latest_edit.is_none() => {
                Some("Turn completed")
            }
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
    let selected = latest_edit
        .map(|(index, _)| index)
        .max(latest_check.map(|(index, ..)| index))
        .or(terminal.map(|(index, ..)| index))
        .or_else(|| entries.len().checked_sub(1));

    Review {
        summary,
        entries,
        selected,
    }
}

#[derive(Clone, Copy)]
pub(super) enum CheckTiming {
    NoCheck,
    NoLaterCheck,
    OrderUnknown,
    LaterCheck,
}

impl CheckTiming {
    pub(super) fn after_change(check: Option<u64>, change: u64) -> Self {
        match check {
            None => Self::NoCheck,
            // A stable display order does not establish a time order.
            Some(check) if check == 0 || change == 0 || check == change => Self::OrderUnknown,
            Some(check) if check < change => Self::NoLaterCheck,
            Some(_) => Self::LaterCheck,
        }
    }

    pub(super) fn note(self, partial: bool) -> Option<&'static str> {
        match (self, partial) {
            (Self::NoCheck, false) => Some("No check recorded in this scope."),
            (Self::NoCheck, true) => Some("No check recorded on this page."),
            (Self::NoLaterCheck, false) => Some("No later check recorded in this scope."),
            (Self::NoLaterCheck, true) => Some("No later check recorded on this page."),
            (Self::OrderUnknown, _) => Some("Check/change order unknown from recorded times."),
            (Self::LaterCheck, _) => None,
        }
    }
}

pub(super) fn describe_review_observation(row: &Observation) -> (&'static str, String) {
    match &row.kind {
        ObservationKind::FileChange(change) => {
            let noun = if change.files == 1 {
                "target"
            } else {
                "targets"
            };
            (
                "File change",
                format!("{} reported {noun} · write unverified", change.files),
            )
        }
        ObservationKind::FileEdit(_) => {
            let (_, details) = describe_observation(row);
            ("Reported edit", details)
        }
        _ => describe_observation(row),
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
