//! Focused UX34-14 reviewed-state and resurfacing behavior over the workspace.

use super::tests::{catalog, press, session};
use super::*;
use crate::reviewed::{self, ResurfaceCause, ReviewState};
use crate::{HomeReview, RecordedTurn};
use crossterm::event::KeyCode;
use std::sync::mpsc;

fn reviewed_rows(workspace: &Workspace) -> Vec<&RecordedSession> {
    workspace
        .agents
        .catalog
        .as_ref()
        .expect("catalog loaded")
        .sessions
        .iter()
        .collect()
}

fn with_review_evidence(
    mut row: RecordedSession,
    state: &str,
    turn: &str,
    changed_at: u64,
) -> RecordedSession {
    row.home_evidence.review = Some(Box::new(HomeReview {
        turn: RecordedTurn {
            harness_id: row.harness_id.clone(),
            session_id: row.session_id.clone(),
            turn_id: turn.into(),
            worker_id: row.worker_id.clone(),
            snapshot_id: row.snapshot_id,
            observed_at_unix_ns: changed_at,
            lifecycle: Some((state.into(), None)),
        },
        changed_at_unix_ns: changed_at,
        summary: Some("Synthetic recorded outcome".into()),
    }));
    row
}

fn page_with(rows: Vec<RecordedSession>, day: std::ops::Range<u64>) -> SessionCatalog {
    let mut page = catalog(rows);
    page.local_day = day;
    page
}

fn workspace_with(row: RecordedSession, day: std::ops::Range<u64>) -> Workspace {
    let mut workspace = Workspace::new();
    workspace.agents.update(page_with(vec![row], day));
    workspace
}

#[test]
fn space_marks_selected_work_reviewed_without_changing_outcome_or_home_review() {
    let mut row = session("harness.fixture", "review-me", "completed", None);
    row.turn_id = Some("turn-1".into());
    row.reason = Some("Recorded completion reason".into());
    row.history_identity = Some("history-reviewed".into());
    let row = with_review_evidence(row, "completed", "turn-1", 10);
    let mut workspace = workspace_with(row, 0..100);
    assert_eq!(workspace.agents.home_sections.for_review.len(), 1);

    let before = workspace.agents.current().unwrap().clone();
    let before_lifecycle = crate::lifecycle::assess_session(&before);
    let before_outcome = crate::outcome::agent_outcome(&before);
    let (sender, requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Char(' ')));
    match requests.try_recv().expect("mark reviewed request") {
        WorkspaceRequest::MarkReviewed(target) => {
            assert_eq!(target.session_id, "review-me");
            assert!(!target.reviewed);
        }
        _ => panic!("expected MarkReviewed request"),
    }
    workspace.finish(Ok(WorkspaceResponse::ReviewSaved));

    let after = workspace.agents.current().unwrap();
    assert_eq!(reviewed::state(after), ReviewState::Reviewed);
    assert!(
        reviewed::execution_unchanged(&before, after),
        "review acknowledgement must not rewrite recorded lifecycle or evidence"
    );
    assert_eq!(crate::lifecycle::assess_session(after), before_lifecycle);
    let after_outcome = crate::outcome::agent_outcome(after);
    assert_eq!(after_outcome.condition, before_outcome.condition);
    assert_eq!(after_outcome.detail, before_outcome.detail);
    assert_eq!(after.state, before.state);
    assert_eq!(after.reason, before.reason);
    assert_eq!(after.turn_id, before.turn_id);
    assert!(after.home_evidence.review.is_some());

    // Acknowledged work leaves Home For review immediately and remains
    // reachable through All and Ready, while To review no longer includes it.
    assert!(workspace.agents.home_sections.for_review.is_empty());
    assert!(Filter::All.accepts(after));
    assert!(Filter::Finished.accepts(after));
    assert!(!Filter::ToReview.accepts(after));
}

#[test]
fn space_does_not_mark_running_work_reviewed() {
    let row = session("harness.fixture", "running", "running", None);
    let mut workspace = workspace_with(row, 0..100);
    let before = workspace.agents.current().unwrap().clone();
    let (sender, requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Char(' ')));
    assert!(
        requests.try_recv().is_err(),
        "active work is not acknowledged as reviewed"
    );
    assert!(workspace.pending.is_none());
    assert_eq!(workspace.agents.current().unwrap(), &before);
}

#[test]
fn stale_mark_response_cannot_acknowledge_newer_evidence() {
    let old = session("harness.fixture", "review-me", "completed", None);
    let mut workspace = workspace_with(old.clone(), 0..100);
    let mut newer = old.clone();
    newer.review_version = ReviewVersion {
        receipt_sequence: 8,
        retained_observations: 3,
    };
    newer.snapshot_id = 10.into();
    newer.state = Some("failed".into());
    newer.reason = Some("New failure after older acknowledgement started".into());
    newer.turn_id = Some("turn-2".into());
    let newer = with_review_evidence(newer, "failed", "turn-2", 20);
    workspace
        .agents
        .update(page_with(vec![newer.clone()], 0..100));
    let before = workspace.agents.current().unwrap().clone();

    workspace.pending = Some(Change::MarkReviewed(old));
    workspace.finish(Ok(WorkspaceResponse::ReviewSaved));

    let after = workspace.agents.current().unwrap();
    assert!(!after.reviewed);
    assert_eq!(reviewed::state(after), ReviewState::Unreviewed);
    assert!(reviewed::execution_unchanged(&before, after));
    assert_eq!(workspace.agents.home_sections.for_review.len(), 1);
}

#[test]
fn new_failure_resurfaces_reviewed_row_and_reviewed_completion_stays_visible() {
    let mut completed = session("harness.fixture", "review-me", "completed", None);
    completed.turn_id = Some("turn-1".into());
    completed.reviewed = true;
    completed.history_identity = Some("history-reviewed".into());
    let mut workspace = workspace_with(completed.clone(), 0..100);
    assert!(Filter::All.accepts(&completed));
    assert!(Filter::Finished.accepts(&completed));
    assert!(!Filter::ToReview.accepts(&completed));
    assert_eq!(workspace.agents.home_sections.for_review.len(), 0);

    let mut failed = session("harness.fixture", "review-me", "failed", None);
    failed.turn_id = Some("turn-2".into());
    failed.worker_id = Some("worker-2".into());
    failed.history_identity = Some("history-reviewed".into());
    failed.review_version = ReviewVersion {
        receipt_sequence: 8,
        retained_observations: 3,
    };
    failed.snapshot_id = 11.into();
    failed = with_review_evidence(failed, "failed", "turn-2", 20);
    failed.reviewed = false;
    let resurfaced = reviewed::resurface_catalog(
        &reviewed_rows(&workspace)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>(),
        std::slice::from_ref(&failed),
    );
    assert_eq!(resurfaced.len(), 1);
    assert_eq!(resurfaced[0].cause, ResurfaceCause::NewFailure);
    assert_eq!(resurfaced[0].identity.turn_id.as_deref(), Some("turn-2"));
    assert_eq!(
        resurfaced[0].identity.worker_id.as_deref(),
        Some("worker-2")
    );

    workspace
        .agents
        .update(page_with(vec![failed.clone()], 0..100));
    let current = workspace.agents.current().unwrap();
    assert!(!current.reviewed);
    assert_eq!(reviewed::state(current), ReviewState::Unreviewed);
    assert!(Filter::All.accepts(current));
    assert!(Filter::Attention.accepts(current));
    assert!(Filter::ToReview.accepts(current));
    assert!(!Filter::Finished.accepts(current));
    assert_eq!(workspace.agents.home_sections.for_review.len(), 1);
}

#[test]
fn enrichment_preserves_local_reviewed_state_only_for_same_evidence() {
    let mut row = session("harness.fixture", "review-me", "completed", None);
    row.history_identity = Some("history-reviewed".into());
    row.reviewed = true;
    let mut agents = AgentList::default();
    agents.update(catalog(vec![row.clone()]));

    // Enrichment of the same base snapshot/evidence keeps the local mark.
    let mut enriched = row.clone();
    enriched.reviewed = false;
    enriched.review_status_known = false;
    enriched.task_title = Some("Enriched label".into());
    assert!(agents.enrich(catalog(vec![enriched]), 1));
    let current = agents.current().unwrap();
    assert!(current.reviewed);
    assert!(current.review_status_known);

    // A new session revision cannot be enriched over the old base page; a
    // full refresh is required and stays unreviewed.
    let mut changed = row.clone();
    changed.review_version = ReviewVersion {
        receipt_sequence: 8,
        retained_observations: 3,
    };
    changed.state = Some("failed".into());
    changed.turn_id = Some("turn-2".into());
    changed.reviewed = false;
    changed.review_status_known = true;
    assert!(!agents.enrich(catalog(vec![changed.clone()]), 1));
    agents.update(page_with(vec![changed], 0..100));
    let current = agents.current().unwrap();
    assert!(!current.reviewed);
    assert_eq!(reviewed::state(current), ReviewState::Unreviewed);
}
