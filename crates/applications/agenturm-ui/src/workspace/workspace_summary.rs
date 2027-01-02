//! Workspace summary grouped by exact project with direct links to runs.
//!
//! This module is presentation-neutral: it consumes only admitted roster
//! metadata (`RecordedSession`) and never guesses unseen changes or outcomes.
//! Every entry carries the exact owner key of the row that opened it so two
//! projects with the same title open their own runs. Groups are emitted only
//! when they contain at least one actionable run link; there are no bare
//! category totals.
//!
//! Included from `loaded_view.rs` for isolated validation until the shell
//! wires it into the workspace overview and Home routes.

#![allow(dead_code)]

use crate::RecordedSession;
use std::collections::{BTreeMap, BTreeSet};

/// Attention category for one actionable run entry.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum WorkspaceSummaryKind {
    Waiting,
    Failure,
    RecentOutcome,
}

impl WorkspaceSummaryKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Needs you",
            Self::Failure => "Failure",
            Self::RecentOutcome => "Recent outcome",
        }
    }
}

/// Exact owner key used to open the run from the loaded catalog.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct WorkspaceRunKey {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
}

/// One actionable entry with a direct link to its exact run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceSummaryEntry {
    pub kind: WorkspaceSummaryKind,
    /// Exact catalogue row key.
    pub run: WorkspaceRunKey,
    /// Safe human run label (admitted title or provider/project fallback).
    pub run_label: String,
    pub runtime: String,
    /// Operator-facing concern/result without raw reason codes.
    pub detail: String,
    /// Recorded event time; `None` when the source did not record one.
    pub when_unix_ns: Option<u64>,
    /// Exact request event when this entry came from a pending request.
    pub request_event_id: Option<String>,
    /// Exact turn when the entry came from a recorded turn outcome.
    pub turn_id: Option<String>,
}

impl WorkspaceSummaryEntry {
    /// Resolve the exact catalogue row this entry links to. Never guesses a
    /// same-named run in another project.
    pub fn resolve_run<'a>(&self, sessions: &'a [RecordedSession]) -> Option<&'a RecordedSession> {
        sessions.iter().find(|row| {
            row.harness_id == self.run.source_id
                && row.session_id == self.run.session_id
                && row.worker_id == self.run.worker_id
        })
    }
}

/// One project group. `project` is the exact recorded path (or `None` when no
/// project was recorded); `label` is display-only and disambiguated when two
/// different projects share a basename.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceProjectGroup {
    pub project: Option<String>,
    pub label: String,
    pub entries: Vec<WorkspaceSummaryEntry>,
}

/// Workspace-wide grouped summary: only non-empty groups, each action-linked.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceSummary {
    pub groups: Vec<WorkspaceProjectGroup>,
}

impl WorkspaceSummary {
    /// Project the loaded catalog pages into project groups. Runs without a
    /// recorded project are grouped together rather than dropped so waiting
    /// requests remain reachable.
    pub fn from_sessions(sessions: &[RecordedSession]) -> Self {
        let mut raw: BTreeMap<Option<String>, Vec<WorkspaceSummaryEntry>> = BTreeMap::new();
        let mut seen_requests: BTreeSet<(WorkspaceRunKey, String)> = BTreeSet::new();
        for row in sessions {
            let project = recorded_project(row);
            let run_key = WorkspaceRunKey {
                source_id: row.harness_id.clone(),
                session_id: row.session_id.clone(),
                worker_id: row.worker_id.clone(),
            };
            let run_label = row.display_name().into_owned();
            let runtime = row.provider_label().to_owned();
            let mut entries = Vec::new();

            // Waiting needs come from exact recorded pending requests.
            for request in &row.pending_requests {
                if request.owner.source != row.harness_id || request.owner.session != row.session_id
                {
                    continue;
                }
                if !seen_requests.insert((run_key.clone(), request.event_id.clone())) {
                    continue;
                }
                let mut detail = match request.kind {
                    Some(agenturm_kernel::native_review::NativeRequestKind::Approval) => {
                        "Approval requested".to_owned()
                    }
                    Some(agenturm_kernel::native_review::NativeRequestKind::UserInput) => {
                        "Input requested".to_owned()
                    }
                    None => "Request recorded".to_owned(),
                };
                if !request.seen {
                    detail.push_str(" · unseen");
                }
                entries.push(WorkspaceSummaryEntry {
                    kind: WorkspaceSummaryKind::Waiting,
                    run: run_key.clone(),
                    run_label: run_label.clone(),
                    runtime: runtime.clone(),
                    detail,
                    when_unix_ns: (request.timestamp > 0).then_some(request.timestamp),
                    request_event_id: Some(request.event_id.clone()),
                    turn_id: request.owner.turn.clone(),
                });
            }

            // Failures come only from recorded failed or interrupted states
            // (session/worker lifecycle or bounded worker failures).
            let failed_state = row
                .state
                .as_deref()
                .filter(|state| matches!(*state, "failed" | "interrupted"));
            let failed_worker = row
                .worker_failures
                .iter()
                .find(|failure| matches!(failure.state.as_str(), "failed" | "interrupted"));
            let review_failed = row.home_evidence.review.as_deref().and_then(|review| {
                review.turn.lifecycle.as_ref().and_then(|(state, _)| {
                    matches!(state.as_str(), "failed" | "interrupted").then_some(state.clone())
                })
            });
            let mut failure_added = false;
            if let Some(state) = failed_state
                .or(failed_worker.map(|failure| failure.state.as_str()))
                .or(review_failed.as_deref())
            {
                let detail = if row.worker_id.is_some() || failed_worker.is_some() {
                    if state == "interrupted" {
                        "Worker run interrupted".to_owned()
                    } else {
                        "Worker run failed".to_owned()
                    }
                } else if state == "interrupted" {
                    "Run interrupted".to_owned()
                } else {
                    "Run failed".to_owned()
                };
                let when = row
                    .home_evidence
                    .review
                    .as_deref()
                    .map(|review| review.changed_at_unix_ns)
                    .filter(|at| *at > 0)
                    .or_else(|| (row.updated_at_unix_ns > 0).then_some(row.updated_at_unix_ns));
                entries.push(WorkspaceSummaryEntry {
                    kind: WorkspaceSummaryKind::Failure,
                    run: run_key.clone(),
                    run_label: run_label.clone(),
                    runtime: runtime.clone(),
                    detail,
                    when_unix_ns: when,
                    request_event_id: None,
                    turn_id: row
                        .home_evidence
                        .review
                        .as_deref()
                        .map(|review| review.turn.turn_id.clone()),
                });
                failure_added = true;
            }

            // Recent outcomes require a recorded review fact; a completed
            // state alone is not a guessed recent result.
            if !failure_added && let Some(review) = row.home_evidence.review.as_deref() {
                let (detail, when) = recent_outcome_detail(review);
                if let Some(detail) = detail {
                    entries.push(WorkspaceSummaryEntry {
                        kind: WorkspaceSummaryKind::RecentOutcome,
                        run: run_key.clone(),
                        run_label,
                        runtime,
                        detail,
                        when_unix_ns: (when > 0).then_some(when),
                        request_event_id: None,
                        turn_id: Some(review.turn.turn_id.clone()),
                    });
                }
            }

            if !entries.is_empty() {
                raw.entry(project).or_default().extend(entries);
            }
        }

        let labels = project_labels(raw.keys());
        let mut groups = raw
            .into_iter()
            .map(|(project, mut entries)| {
                entries.sort_by(|left, right| {
                    left.kind
                        .cmp(&right.kind)
                        .then_with(|| right.when_unix_ns.cmp(&left.when_unix_ns))
                        .then_with(|| left.run.cmp(&right.run))
                        .then_with(|| left.detail.cmp(&right.detail))
                });
                let label = labels
                    .get(&project)
                    .cloned()
                    .unwrap_or_else(|| project_label(&project));
                WorkspaceProjectGroup {
                    project,
                    label,
                    entries,
                }
            })
            .collect::<Vec<_>>();
        groups.sort_by(|left, right| {
            let urgency = |group: &WorkspaceProjectGroup| {
                group
                    .entries
                    .iter()
                    .map(|entry| entry.kind)
                    .min()
                    .unwrap_or(WorkspaceSummaryKind::RecentOutcome)
            };
            urgency(left)
                .cmp(&urgency(right))
                .then_with(|| left.label.cmp(&right.label))
                .then_with(|| left.project.cmp(&right.project))
        });
        Self { groups }
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Render a compact, action-free text projection used by tests and
    /// fallback surfaces: a project heading followed only by run-linked
    /// entries. No bare category totals are emitted.
    pub fn render_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for group in &self.groups {
            lines.push(format!(" {}", group.label));
            for entry in &group.entries {
                let when = entry
                    .when_unix_ns
                    .map(crate::time_format::timestamp)
                    .map(|stamp| format!(" · {stamp}"))
                    .unwrap_or_default();
                lines.push(format!(
                    "  {} · {} · {} · {}{}",
                    entry.kind.label(),
                    entry.run_label,
                    entry.runtime,
                    entry.detail,
                    when
                ));
            }
        }
        lines
    }
}

fn recorded_project(row: &RecordedSession) -> Option<String> {
    row.project_origin?;
    row.project_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
}

fn project_label(project: &Option<String>) -> String {
    let Some(path) = project else {
        return "Unrecorded project".into();
    };
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// Shortest unique suffix per distinct project path, so two projects sharing
/// a basename remain distinguishable while their exact paths stay separate.
fn project_labels<'a>(
    projects: impl Iterator<Item = &'a Option<String>>,
) -> BTreeMap<Option<String>, String> {
    let keys: Vec<Option<String>> = projects.cloned().collect();
    let paths: Vec<&str> = keys
        .iter()
        .filter_map(|key| key.as_deref())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for path in &paths {
        for suffix in std::iter::once(*path).chain(
            path.match_indices('/')
                .map(|(index, _)| &path[index + 1..])
                .filter(|suffix| !suffix.is_empty()),
        ) {
            *counts.entry(suffix).or_insert(0) += 1;
        }
    }
    let mut labels = BTreeMap::new();
    for key in &keys {
        let label = match key.as_deref() {
            None => "Unrecorded project".to_owned(),
            Some(path) => {
                let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
                let mut chosen = path.to_owned();
                for depth in 1..=parts.len() {
                    let suffix = parts[parts.len() - depth..].join("/");
                    let own = path == suffix
                        || path
                            .strip_suffix(&suffix)
                            .is_some_and(|prefix| prefix.ends_with('/'));
                    if counts.get(suffix.as_str()).copied().unwrap_or(0) == usize::from(own) {
                        chosen = suffix;
                        break;
                    }
                }
                chosen
            }
        };
        labels.insert(key.clone(), label);
    }
    labels
}

/// A recorded review fact is the only evidence for a recent outcome. Return
/// `None` when no outcome state/summary was recorded.
fn recent_outcome_detail(review: &crate::HomeReview) -> (Option<String>, u64) {
    let when = review.changed_at_unix_ns;
    let state = review
        .turn
        .lifecycle
        .as_ref()
        .map(|(state, _)| state.as_str());
    let summary = review
        .summary
        .as_deref()
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|text| !text.is_empty() && !looks_like_identifier(text));
    let detail = match (state, summary) {
        (_, Some(summary)) => Some(summary),
        (Some("completed" | "ended" | "succeeded"), None) => Some("Turn completed".to_owned()),
        (Some("failed"), None) => Some("Turn failed".to_owned()),
        (Some("interrupted"), None) => Some("Turn interrupted".to_owned()),
        (None, None) => None,
        (Some(_), None) => Some("Recorded outcome".to_owned()),
    };
    (detail, when)
}

fn looks_like_identifier(text: &str) -> bool {
    crate::display_title::uuid(text.as_bytes())
        || (matches!(text.len(), 32 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        HomeEvidence, HomeReview, ProjectOrigin, RecordedTurn, RequestEntry, RequestProof,
        ReviewVersion, WorkerOutcome,
    };
    use agenturm_kernel::ReadSnapshot;
    use agenturm_kernel::native_review::NativeRequestKind;

    fn session(source: &str, id: &str, project: &str, title: &str) -> RecordedSession {
        RecordedSession {
            harness_id: source.into(),
            provider_display_name: None,
            session_id: id.into(),
            worker_id: None,
            task_title: (!title.is_empty()).then(|| title.into()),
            native_context: None,
            project_path: Some(project.into()),
            project_origin: Some(ProjectOrigin::NativeRecordedWorkspace),
            updated_at_unix_ns: 1_000_000_000,
            snapshot_id: ReadSnapshot::from(3),
            state: Some("completed".into()),
            reason: Some("raw_reason_code_never_shown".into()),
            turn_id: Some("turn-1".into()),
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: ReviewVersion {
                receipt_sequence: 1,
                retained_observations: 1,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        }
    }

    fn pending(source: &str, session_id: &str, event_id: &str, at: u64) -> RequestEntry {
        RequestEntry {
            owner: crate::WorkAnchor {
                source: source.into(),
                session: session_id.into(),
                worker: None,
                turn: Some("turn-1".into()),
            },
            event_id: event_id.into(),
            revision: 0,
            timestamp: at,
            reason: "raw_reason".into(),
            kind: Some(NativeRequestKind::Approval),
            command: Some("secret command --token".into()),
            seen: false,
            proof: RequestProof {
                snapshot_id: ReadSnapshot::from(3),
                history_identity: None,
            },
        }
    }

    fn recorded_review(state: &str, summary: Option<&str>, at: u64) -> HomeEvidence {
        HomeEvidence {
            observed: None,
            review: Some(Box::new(HomeReview {
                turn: RecordedTurn {
                    harness_id: "harness.synthetic".into(),
                    session_id: "session".into(),
                    turn_id: "turn-1".into(),
                    worker_id: None,
                    snapshot_id: ReadSnapshot::from(3),
                    observed_at_unix_ns: at,
                    lifecycle: Some((state.into(), None)),
                },
                changed_at_unix_ns: at,
                summary: summary.map(Into::into),
            })),
            working_at_unix_ns: None,
        }
    }

    #[test]
    fn workspace_summary_groups_waiting_failures_and_outcomes_by_project_without_totals() {
        let mut waiting = session(
            "harness.pi",
            "wait-run",
            "/work/payments-api",
            "Checkout review",
        );
        waiting.state = Some("running".into());
        waiting.pending_requests.push(pending(
            "harness.pi",
            "wait-run",
            "request-event",
            5_000_000_000,
        ));
        let mut failed = session(
            "harness.claude",
            "fail-run",
            "/work/payments-api",
            "Retry order",
        );
        failed.state = Some("failed".into());
        let mut recent = session(
            "harness.codex",
            "done-run",
            "/work/storefront",
            "Receipt layout",
        );
        recent.home_evidence = recorded_review(
            "completed",
            Some("Tests passed · reported edit"),
            8_000_000_000,
        );
        let mut quiet = session(
            "harness.codex",
            "quiet-run",
            "/work/storefront",
            "No recorded outcome",
        );
        quiet.home_evidence = HomeEvidence::default();

        let summary = WorkspaceSummary::from_sessions(&[waiting, failed, recent, quiet]);
        assert_eq!(summary.groups.len(), 2);
        let payments = summary
            .groups
            .iter()
            .find(|group| group.project.as_deref() == Some("/work/payments-api"))
            .unwrap();
        assert!(
            payments
                .entries
                .iter()
                .any(|entry| entry.kind == WorkspaceSummaryKind::Waiting)
        );
        assert!(
            payments
                .entries
                .iter()
                .any(|entry| entry.kind == WorkspaceSummaryKind::Failure)
        );
        let storefront = summary
            .groups
            .iter()
            .find(|group| group.project.as_deref() == Some("/work/storefront"))
            .unwrap();
        assert!(
            storefront
                .entries
                .iter()
                .all(|entry| entry.kind == WorkspaceSummaryKind::RecentOutcome)
        );
        assert!(
            storefront
                .entries
                .iter()
                .all(|entry| entry.run.session_id != "quiet-run"),
            "completed state without a recorded outcome is not guessed into the summary"
        );
        let lines = summary.render_lines();
        for line in &lines {
            let trimmed = line.trim();
            assert!(!trimmed.is_empty());
            if !line.starts_with("  ") {
                assert!(
                    !trimmed.chars().any(|ch| ch.is_ascii_digit()),
                    "project heading must not be a bare category total: {line}"
                );
            }
        }
        let rendered = lines.join("\n");
        assert!(
            rendered.contains("Approval requested · unseen"),
            "{rendered}"
        );
        assert!(rendered.contains("Run failed"), "{rendered}");
        assert!(rendered.contains("Tests passed"), "{rendered}");
        for private in ["secret command", "raw_reason", "raw_reason_code"] {
            assert!(!rendered.contains(private), "leaked {private}: {rendered}");
        }
        // Every entry links to a run; there is no group with no actionable row.
        for group in &summary.groups {
            assert!(!group.entries.is_empty());
            for entry in &group.entries {
                assert!(entry.resolve_run(&[]).is_none());
                assert!(!entry.run.session_id.is_empty());
            }
        }
    }

    #[test]
    fn workspace_summary_same_title_projects_open_their_own_runs() {
        let first = {
            let mut row = session(
                "harness.pi",
                "session-a",
                "/work/alpha/app",
                "Checkout review",
            );
            row.task_title = Some("Checkout review".into());
            row.pending_requests
                .push(pending("harness.pi", "session-a", "a-request", 10));
            row
        };
        let second = {
            let mut row = session(
                "harness.pi",
                "session-b",
                "/work/beta/app",
                "Checkout review",
            );
            row.task_title = Some("Checkout review".into());
            row.pending_requests
                .push(pending("harness.pi", "session-b", "b-request", 10));
            row
        };
        let catalog = vec![first, second];
        let summary = WorkspaceSummary::from_sessions(&catalog);
        assert_eq!(summary.groups.len(), 2, "same basename still two projects");
        assert_ne!(summary.groups[0].label, summary.groups[1].label);
        assert!(summary.groups[0].label.ends_with("app"));
        assert!(summary.groups[1].label.ends_with("app"));
        let mut resolved = Vec::new();
        for group in &summary.groups {
            assert_eq!(group.entries.len(), 1);
            let entry = &group.entries[0];
            let row = entry
                .resolve_run(&catalog)
                .expect("direct link resolves one run");
            assert_eq!(row.project_path.as_deref(), group.project.as_deref());
            resolved.push((row.session_id.clone(), row.project_path.clone()));
        }
        resolved.sort();
        assert_eq!(
            resolved,
            vec![
                ("session-a".into(), Some("/work/alpha/app".into())),
                ("session-b".into(), Some("/work/beta/app".into())),
            ]
        );
        // Opening one project's entry never selects the other project's run.
        let a = summary
            .groups
            .iter()
            .find(|group| group.project.as_deref() == Some("/work/alpha/app"))
            .unwrap()
            .entries[0]
            .resolve_run(&catalog)
            .unwrap();
        assert_eq!(a.session_id, "session-a");
        assert_eq!(a.project_path.as_deref(), Some("/work/alpha/app"));
    }

    #[test]
    fn workspace_summary_counts_worker_failure_and_omits_raw_reason() {
        let mut row = session("harness.claude", "session-w", "/work/app", "Delegated task");
        row.worker_id = Some("worker-1".into());
        row.state = Some("running".into());
        row.worker_failures.push(WorkerOutcome {
            worker_id: "worker-2".into(),
            turn_id: Some("turn-2".into()),
            state: "failed".into(),
            reason: Some("raw_provider_reason".into()),
        });
        let summary = WorkspaceSummary::from_sessions(&[row.clone()]);
        assert_eq!(summary.groups.len(), 1);
        let entry = &summary.groups[0].entries[0];
        assert_eq!(entry.kind, WorkspaceSummaryKind::Failure);
        assert_eq!(entry.detail, "Worker run failed");
        let rendered = summary.render_lines().join("\n");
        assert!(!rendered.contains("raw_provider_reason"), "{rendered}");
        assert_eq!(entry.resolve_run(&[row]).unwrap().session_id, "session-w");
    }

    #[test]
    fn workspace_summary_project_without_lifecycle_is_absent_and_empty_is_empty() {
        let mut row = session("harness.kiro", "session-k", "/work/k", "Kiro run");
        row.project_origin = None;
        row.state = None;
        row.reason = None;
        row.pending_requests.clear();
        row.home_evidence = HomeEvidence::default();
        let summary = WorkspaceSummary::from_sessions(&[row]);
        assert!(summary.is_empty());
        assert!(summary.render_lines().is_empty());
    }
}
