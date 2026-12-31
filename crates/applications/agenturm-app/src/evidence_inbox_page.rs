//! Opt-in evidence review inbox projection for the shared UI shell.
//!
//! This adapter is only called when the operator explicitly opts in through
//! `AGENTURM_EVIDENCE_INBOX=1`. It reads one bounded saved-history page from
//! the existing store, projects per-session and per-worker work summaries and
//! capture coverage from already admitted metadata, and reduces them through
//! the shared kernel exception and priority contracts. It never starts
//! collection, enables capture, reads native transcripts, or executes a
//! command.

use agenturm_ui::RecordedSession;
use agenturm_ui::evidence_inbox::InboxState;

/// Display-only project basename. Raw workspace paths never enter the inbox.
pub(crate) fn project_label(row: &RecordedSession) -> Option<String> {
    let _origin = row.project_origin?;
    let project = row.project_path.as_deref()?.trim();
    let name = std::path::Path::new(project).file_name()?.to_string_lossy();
    let name = name.trim();
    (!name.is_empty() && !name.chars().any(char::is_control)).then(|| name.to_owned())
}

/// Safe runtime/provider display label. Raw source identifiers never enter an
/// ordinary label; an empty provider label falls back to a neutral runtime.
pub(crate) fn runtime_label(row: &RecordedSession) -> String {
    let label = row.provider_label().trim();
    if label.is_empty() || label == row.harness_id {
        "Unknown runtime".into()
    } else {
        label.to_owned()
    }
}

/// Optional safe worker display name. Only metadata already attached to the
/// exact worker row may supply it, and identifier-shaped or raw values are
/// rejected instead of being echoed.
pub(crate) fn safe_worker_name(row: &RecordedSession, worker_id: Option<&str>) -> Option<String> {
    let worker_id = worker_id.filter(|worker| !worker.is_empty())?;
    if row.worker_id.as_deref() != Some(worker_id) {
        return None;
    }
    let name = row.native_context.as_deref()?.agent_name.as_deref()?.trim();
    let raw = [
        Some(row.harness_id.as_str()),
        Some(row.session_id.as_str()),
        row.worker_id.as_deref(),
        row.turn_id.as_deref(),
    ];
    let usable = !name.is_empty()
        && name.len() <= 80
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
        && !raw
            .into_iter()
            .flatten()
            .any(|token| !token.is_empty() && name == token);
    usable.then(|| name.to_owned())
}

pub(crate) const MAX_INBOX_SESSIONS: usize = 24;
pub(crate) const INBOX_OBSERVATION_LIMIT: usize = 500;

/// Build a bounded evidence review inbox from saved history.
///
/// The page and per-session reads are bounded. Any omitted session or
/// truncated observation page is reflected in the reduction's truncation and
/// capture coverage; it is never presented as complete history. The page is
/// assembled in the explicit saved-history mode and includes ordinary workers
/// and finished sessions even when no failure or wait is recorded.
pub(crate) fn build_inbox_state(
    store: &impl crate::HistoryReader,
    db: &std::path::Path,
) -> Result<InboxState, String> {
    crate::decision_page::build_saved_inbox_state(store, db).map_err(|failure| failure.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
    };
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
