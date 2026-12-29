//! Shared validation for pinned failure-volume and worker-turn reads.

use agenturm_kernel::ReadSnapshot;
use agenturm_ui::SelectedHistory;
use std::path::Path;

pub(super) const HISTORY_CHANGED: &str =
    "Investigation history changed. Reopen the cockpit and select fresh evidence.";
pub(super) const SELECTED_HISTORY_CHANGED: &str =
    "Selected history changed. Return to Agents and refresh before searching again.";

pub(super) fn validate_failure_history(
    requested_identity: Option<&str>,
    actual_identity: Option<&str>,
    selected_history: Option<&SelectedHistory>,
    snapshot_id: Option<ReadSnapshot>,
    workspace: &Path,
) -> Result<(), String> {
    let history_matches = requested_identity.is_none() || requested_identity == actual_identity;
    let Some(selection) = selected_history else {
        return history_matches
            .then_some(())
            .ok_or_else(|| HISTORY_CHANGED.into());
    };
    if !history_matches {
        return Err(SELECTED_HISTORY_CHANGED.into());
    }
    // Persisted selections carry a durable history identity and a pinned
    // snapshot/incarnation, so live collector writes stay valid under that
    // fence and must not be rejected merely because the file changed.
    let persisted = requested_identity.is_some()
        || snapshot_id.is_some_and(|snapshot| snapshot.incarnation().is_some());
    if let Some(file) = selection.local_file {
        let current = crate::roster_refresh::database_stamp(workspace)
            .and_then(crate::roster_refresh::DatabaseStamp::history_file_binding)
            .is_some_and(|current| {
                current.identity == file.identity
                    // Atomic replacement changes the file identity. Legacy
                    // archives have no persisted identity or incarnation to
                    // revalidate, so also require an unchanged file version
                    // (length + ctime) to catch a same-inode in-place rewrite;
                    // such archives cannot distinguish that rewrite from an
                    // ordinary live write.
                    && (persisted || current.version == file.version)
            });
        if !current {
            return Err(SELECTED_HISTORY_CHANGED.into());
        }
    } else if !persisted {
        return Err(
            "The reader cannot verify the selected history. Refresh Agents and try again.".into(),
        );
    }
    Ok(())
}
