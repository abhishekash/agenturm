//! Opt-in evidence review inbox projection for the shared UI shell.
//!
//! This adapter is only called when the operator explicitly opts in through
//! `AGENTURM_EVIDENCE_INBOX=1`. It reads one bounded saved-history page from
//! the existing store, projects per-session work summaries and capture
//! coverage from already admitted metadata, and reduces them through the
//! shared kernel exception contract. It never starts collection, enables
//! capture, reads native transcripts, or executes a command.

use agenturm_kernel::evidence_contracts::CaptureCoverage;
use agenturm_kernel::exception_candidates::reduce_exception_candidates;
use agenturm_kernel::work_summary::WorkSummary;
use agenturm_kernel::{Observation, ObservationQuery, Snapshot};
use agenturm_ui::evidence_inbox::{
    InboxAvailability, InboxCatalog, InboxOwner, InboxRouteLookup, InboxState,
};

use crate::session_evidence::capture_quality::{CaptureDiagnostics, project_capture_quality};
use crate::session_evidence::summary::project_session_summary;
use crate::{HistoryReader, basic_session_catalog, enrich_session_catalog, query_roster_page};

/// Display-only project basename. Raw workspace paths never enter the inbox.
fn project_label(row: &agenturm_ui::RecordedSession) -> Option<String> {
    let _origin = row.project_origin?;
    let project = row.project_path.as_deref()?.trim();
    let name = std::path::Path::new(project).file_name()?.to_string_lossy();
    (!name.is_empty()).then(|| name.into_owned())
}

pub(crate) const MAX_INBOX_SESSIONS: usize = 24;
pub(crate) const INBOX_OBSERVATION_LIMIT: usize = 500;

/// Build a bounded evidence review inbox from saved history.
///
/// The page and per-session reads are bounded. Any omitted session or
/// truncated observation page is reflected in the reduction's truncation and
/// capture coverage; it is never presented as complete history.
pub(crate) fn build_inbox_state(
    store: &impl HistoryReader,
    db: &std::path::Path,
) -> Result<InboxState, String> {
    let mut page = query_roster_page(store, None)?;
    let mut catalog = basic_session_catalog(store, &page);
    enrich_session_catalog(store, db, &mut page, &mut catalog, false, None);

    let truncated_sessions = catalog.sessions.len() > MAX_INBOX_SESSIONS;
    let sessions = &catalog.sessions[..catalog.sessions.len().min(MAX_INBOX_SESSIONS)];

    let mut summaries: Vec<WorkSummary> = Vec::with_capacity(sessions.len());
    let mut observations: Vec<Observation> = Vec::new();
    let mut any_truncated = truncated_sessions;
    for row in sessions {
        let query = ObservationQuery {
            harness_id: Some(row.harness_id.clone()),
            session_id: Some(row.session_id.clone()),
            before: None,
            snapshot_id: Some(row.snapshot_id),
            limit: INBOX_OBSERVATION_LIMIT,
        };
        let observation_page = match store.query_review_history(&query, None, None) {
            Ok(Some(page)) => page,
            Ok(None) => store
                .query_observations(&query)
                .map_err(|error| format!("Read inbox evidence failed: {error}"))?,
            Err(error) => return Err(error),
        };
        any_truncated |= observation_page.has_more;
        let evidence: Vec<&Observation> = observation_page.observations.iter().collect();
        summaries.push(project_session_summary(
            row,
            &evidence,
            None,
            observation_page.has_more || truncated_sessions,
        ));
        observations.extend(observation_page.observations);
    }

    let snapshot = Snapshot {
        observations,
        observations_truncated: any_truncated,
        history_snapshot_id: page.snapshot_id,
        ..Snapshot::default()
    };
    let diagnostics = CaptureDiagnostics {
        collection_truncated: truncated_sessions,
        ..CaptureDiagnostics::default()
    };
    let quality = project_capture_quality(&snapshot, &diagnostics);
    let mut captures: Vec<CaptureCoverage> = quality.sources.clone();
    captures.extend(quality.runs.iter().cloned());
    let page_truncated = any_truncated || catalog.older.is_some();
    let reduction = reduce_exception_candidates(&summaries, &captures, page_truncated);

    let mut labels = InboxCatalog::default();
    for row in sessions {
        let runtime = row.provider_label().to_owned();
        labels.insert_source(row.harness_id.clone(), runtime.clone());
        labels.insert_owner(
            row.harness_id.clone(),
            row.session_id.clone(),
            row.worker_id.as_deref(),
            InboxOwner {
                task: row
                    .task_title
                    .as_deref()
                    .map(agenturm_ui::human_task_title)
                    .map(str::to_owned),
                project: project_label(row),
                runtime,
                worker_name: None,
            },
        );
    }
    // Native return states are not guessed here: the app's verified route
    // lookup is not consulted by this read-only projection, so every owner
    // keeps the explicit unknown/unavailable fallback until the existing
    // live route check is wired to the inbox activation path.
    let routes = InboxRouteLookup::default();
    Ok(InboxState::from_reduction(
        &reduction,
        &labels,
        &routes,
        InboxAvailability::Ready,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{ExtensionId, ObservationIdentity, ObservationKind, ObservationStore};
    use agenturm_store::Store;

    #[test]
    fn opt_in_inbox_builds_bounded_queue_from_saved_history() {
        let path = std::env::temp_dir().join(format!(
            "agenturm-evidence-inbox-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        {
            let mut store = Store::open(&path).unwrap();
            let source = ExtensionId::parse("harness.synthetic-inbox").unwrap();
            let mut running = Observation {
                harness_id: source.clone(),
                event_id: "running-1".into(),
                revision: 0,
                identity: ObservationIdentity::session("session-inbox"),
                observed_at_unix_ns: 10,
                kind: ObservationKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            };
            running.identity.turn_id = Some("turn-inbox".into());
            store
                .commit(source.as_str(), None, "loaded", &[running])
                .unwrap();
        }
        let store = Store::open_read_only(&path).unwrap();
        let state = build_inbox_state(&store, &path).unwrap();
        assert!(
            state.queue().items().count() >= 1,
            "a recorded running session must be visible in the inbox"
        );
        assert!(state.queue().items().any(|item| {
            matches!(
                item.kind,
                agenturm_kernel::exception_candidates::ExceptionKind::AgentRunning
            )
        }));
        let _ = std::fs::remove_file(&path);
    }
}
