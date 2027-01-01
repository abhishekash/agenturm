use std::collections::BTreeMap;

use agenturm_kernel::verification_outcome::OutcomeScopeKey;
use agenturm_kernel::work_summary::{CheckResult, FactRef, VerificationStatus};
use agenturm_kernel::{MetricRow, Observation, ObservationKind};

use crate::review_receipt::revision::{self, RevisionScopePresentation};

use super::verification;
use super::{describe_observation, lifecycle, metric, observation_order, timestamp, turn_end};

pub(crate) struct Review {
    pub summary: String,
    pub entries: Vec<ReviewEntry>,
    pub selected: Option<usize>,
    pub reported_state: Option<String>,
    pub revision: Option<RevisionScopePresentation>,
    #[allow(dead_code)] // Read by the turn-review UI projection request.
    pub verification: TurnVerification,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TurnVerification {
    pub status: VerificationStatus,
    pub checks: Vec<TurnCheckState>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TurnCheckState {
    pub category: String,
    pub result: CheckResult,
    pub stale: bool,
    pub ordering_unknown: bool,
    pub requires_rerun: bool,
    pub changes_after: Vec<FactRef>,
}

#[allow(dead_code)] // Read by the turn-review UI projection request.
impl TurnCheckState {
    pub(crate) fn state_label(&self) -> &'static str {
        match self.result {
            CheckResult::Failed => "failed",
            CheckResult::Unknown => "result unknown",
            CheckResult::Passed if self.stale => "stale · rerun required",
            CheckResult::Passed if self.ordering_unknown => "ordering unknown · cannot verify",
            CheckResult::Passed => "current pass",
        }
    }
}

#[allow(dead_code)] // Read by the turn-review UI projection request.
impl TurnVerification {
    pub(crate) fn status_label(&self) -> &'static str {
        verification::status_label(self.status)
    }

    pub(crate) fn summary(&self) -> String {
        if self.checks.is_empty() {
            return "Unverified · no check recorded for this turn".into();
        }
        let checks = self
            .checks
            .iter()
            .map(|check| format!("{} {}", check.category, check.state_label()))
            .collect::<Vec<_>>()
            .join(" · ");
        format!("{} · {checks}", self.status_label())
    }

    pub(crate) fn requires_rerun(&self) -> bool {
        self.checks.iter().any(|check| check.requires_rerun)
    }
}

pub(crate) struct ReviewEntry {
    pub event_id: String,
    pub revision: u32,
    pub kind: &'static str,
    pub label: String,
    pub metadata: Vec<MetricRow>,
}

#[derive(Clone, Copy)]
pub(crate) enum Coverage {
    Complete,
    Partial,
    Historical,
}

impl Coverage {
    pub(crate) fn for_page(current_revisions: bool, partial: bool) -> Self {
        match (current_revisions, partial) {
            (false, _) => Self::Historical,
            (true, true) => Self::Partial,
            (true, false) => Self::Complete,
        }
    }

    fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }

    pub(super) fn note(self) -> Option<&'static str> {
        match self {
            Self::Complete => None,
            Self::Partial => Some("Partial history · other records are outside this page"),
            Self::Historical => {
                Some("Historical records · revisions on this page may be superseded")
            }
        }
    }
}

/// Resolve revisions visible on this page before sorting. On a partial raw
/// read, a superseding revision may be on a different page.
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
pub(crate) fn project(evidence: &[&Observation], coverage: Coverage) -> Review {
    project_with_scope(evidence, None, coverage)
}

pub(crate) fn project_with_scope(
    evidence: &[&Observation],
    scope: Option<&OutcomeScopeKey>,
    coverage: Coverage,
) -> Review {
    let partial = !coverage.is_complete();
    // A selected turn review only considers rows in its exact scope; a
    // sibling worker or turn pass can never enter or verify this summary.
    let filtered: Vec<&Observation> = match scope {
        Some(scope) => evidence
            .iter()
            .copied()
            .filter(|row| OutcomeScopeKey::from_observation(row).as_ref() == Some(scope))
            .collect(),
        None => evidence.to_vec(),
    };
    let mut entries = Vec::new();
    let mut failures = BTreeMap::<_, Vec<&Observation>>::new();
    let mut chronology = CheckChronology::default();
    let (mut latest_check, mut latest_edit, mut terminal) = (None, None, None);
    for row in chronological(&filtered) {
        let index = entries.len();
        match &row.kind {
            ObservationKind::Check { category, result } => {
                chronology.check(row.observed_at_unix_ns);
                latest_check = Some((index, category.as_str(), result.as_str()));
                if !partial {
                    let pending = failures.entry(category.as_str()).or_default();
                    match result.as_str() {
                        "failed" => pending.push(row),
                        "passed" => resolve_retry(row, pending),
                        _ => {}
                    }
                }
            }
            ObservationKind::FileChange(_) | ObservationKind::FileEdit(_) => {
                chronology.change(row.observed_at_unix_ns);
                latest_edit = Some(index);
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

    let timing = chronology.timing();
    let mut remaining_failures = failures.values().map(Vec::len).sum::<usize>();
    // The reported turn outcome is a separate detail, never a check result.
    let mut summary = match (timing, latest_check) {
        (_, Some(_)) if partial => "Check records on this page".into(),
        (_, Some(_)) if !chronology.has_unique_latest_check() => "Check results recorded".into(),
        (Some(CheckTiming::NoLaterCheck), Some((_, category, "passed"))) => {
            format!("Reported change after the {category} passed")
        }
        (_, Some((_, category, "failed"))) => {
            remaining_failures -= 1; // Already named in the summary.
            format!("{category} failed")
        }
        (_, Some((_, category, "passed"))) => format!("{category} passed"),
        (_, Some((_, category, _))) => format!("{category} result unknown"),
        (Some(CheckTiming::NoCheck), None) => String::new(),
        (_, None) if partial => "No check recorded on this page.".into(),
        (_, None) => "No check recorded".into(),
    };
    if let Some(note) = timing.and_then(|timing| timing.note(partial)) {
        if !summary.is_empty() {
            summary.push_str(" · ");
        }
        summary.push_str(note);
    }
    if let Some((_, state, reason)) = terminal
        && !matches!(coverage, Coverage::Historical)
    {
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
    match coverage {
        Coverage::Complete => {}
        Coverage::Partial => summary.push_str(" · partial evidence"),
        Coverage::Historical => summary.push_str(" · historical evidence"),
    }
    let selected = latest_edit
        .max(latest_check.map(|(index, ..)| index))
        .or(terminal.map(|(index, ..)| index))
        .or_else(|| entries.len().checked_sub(1));

    let owned: Vec<Observation> = filtered.iter().map(|row| (**row).clone()).collect();
    let derived_scope = scope
        .cloned()
        .or_else(|| owned.iter().find_map(OutcomeScopeKey::from_observation));
    let revision = derived_scope
        .as_ref()
        .map(|scope| revision::present_for_scope(&owned, scope, None, !coverage.is_complete()));
    let turn_verification = derived_scope
        .as_ref()
        .and_then(|scope| verification::for_scope(&filtered, scope, None, !coverage.is_complete()))
        .map(|scoped| TurnVerification {
            status: scoped.verification_status,
            checks: scoped
                .latest_checks
                .into_iter()
                .map(|check| TurnCheckState {
                    category: check.key.check.clone(),
                    result: check.result,
                    stale: check.stale,
                    ordering_unknown: check.ordering_unknown,
                    requires_rerun: verification::requires_rerun(&check),
                    changes_after: check.changes_after,
                })
                .collect(),
        })
        .unwrap_or(TurnVerification {
            status: VerificationStatus::Unknown,
            checks: Vec::new(),
        });
    let has_artifact_evidence = owned
        .iter()
        .any(|row| matches!(row.kind, ObservationKind::ArtifactRevision(_)));
    let mut review = Review {
        summary,
        entries,
        selected,
        reported_state: terminal.map(|(_, state, reason)| lifecycle(state, reason)),
        revision,
        verification: turn_verification,
    };
    if has_artifact_evidence && let Some(revision) = &review.revision {
        if !review.summary.is_empty() {
            review.summary.push_str(" · ");
        }
        review.summary.push_str(revision.verdict);
    }
    review
}

impl Review {
    /// UI-ready rows for exact-turn verification.
    #[allow(dead_code)] // Wired by the turn-review UI projection request. Turn completion remains a
    /// separate reported state and never becomes a passing check.
    pub(crate) fn verification_rows(&self) -> Vec<MetricRow> {
        let mut rows = Vec::new();
        if self.verification.checks.is_empty() {
            rows.push(metric(
                "Check currency",
                "Unverified · no check recorded for this turn",
            ));
            return rows;
        }
        rows.push(metric("Check currency", self.verification.status_label()));
        for check in &self.verification.checks {
            rows.push(metric(
                "Check",
                format!("{} · {}", check.category, check.state_label()),
            ));
        }
        if let Some(check) = self
            .verification
            .checks
            .iter()
            .find(|check| !check.changes_after.is_empty())
        {
            rows.push(metric(
                "After latest check",
                format!(
                    "{} later edit(s) in this turn · {}",
                    check.changes_after.len(),
                    if check.requires_rerun {
                        "rerun required"
                    } else {
                        "ordering recorded"
                    }
                ),
            ));
        }
        rows
    }
}

#[derive(Default)]
pub(super) struct CheckChronology {
    latest_check: Option<u64>,
    latest_change: Option<u64>,
    undated_check: bool,
    undated_change: bool,
    latest_check_tied: bool,
}

impl CheckChronology {
    pub(super) fn check(&mut self, time: u64) {
        self.undated_check |= time == 0;
        if self.latest_check.is_none_or(|latest| latest <= time) {
            self.latest_check_tied = self.latest_check == Some(time);
            self.latest_check = Some(time);
        }
    }

    pub(super) fn change(&mut self, time: u64) {
        self.undated_change |= time == 0;
        self.latest_change = self.latest_change.max(Some(time));
    }

    fn has_unique_latest_check(&self) -> bool {
        !self.undated_check && !self.latest_check_tied
    }

    fn timing(&self) -> Option<CheckTiming> {
        let change = self.latest_change?;
        Some(match self.latest_check {
            None => CheckTiming::NoCheck,
            Some(check) if self.undated_check || self.undated_change || check == change => {
                CheckTiming::OrderUnknown
            }
            Some(check) if check < change => CheckTiming::NoLaterCheck,
            Some(_) => CheckTiming::LaterCheck,
        })
    }

    pub(super) fn note(&self, coverage: Coverage) -> Option<&'static str> {
        self.timing()
            .and_then(|timing| timing.note(!coverage.is_complete()))
    }
}

#[derive(Clone, Copy)]
enum CheckTiming {
    NoCheck,
    NoLaterCheck,
    OrderUnknown,
    LaterCheck,
}

impl CheckTiming {
    fn note(self, partial: bool) -> Option<&'static str> {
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
    let later = |failure: &Observation| {
        failure.observed_at_unix_ns != 0 && failure.observed_at_unix_ns < pass.observed_at_unix_ns
    };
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
