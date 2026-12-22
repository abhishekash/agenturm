//! Scheduled bounded retention maintenance with fail-closed protection checks.
//!
//! One scheduling opportunity advances at most one bounded batch after saved
//! tasks, pending requests, and pinned evidence have been verified clear.
//! Protected evidence skips the opportunity; unresolved or malformed protection
//! state fails closed without deleting anything.

use crate::evidence_protection::{MAX_PROTECTION_PINS, validate_protection_schema};
use crate::request_index_page::{RequestCursor, RequestQuery};
use crate::{
    RetentionMaintenanceState, RetentionMaintenanceStep, Store, StoreError, WorkspaceLedger,
};
use agenturm_kernel::ObservationQuery;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PENDING_PROTECTION_PAGE_LIMIT: usize = 128;
const PENDING_PROTECTION_MAX_PAGES: usize = 8;

#[derive(Debug)]
pub enum BoundedRetentionOutcome {
    Idle,
    Protected,
    Advanced(RetentionMaintenanceStep),
}

#[derive(Debug)]
pub enum BoundedRetentionError {
    Store(StoreError),
    ProtectionUnresolved(String),
}

impl fmt::Display for BoundedRetentionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => {
                write!(formatter, "Bounded retention maintenance failed: {error}")
            }
            Self::ProtectionUnresolved(reason) => write!(
                formatter,
                "Bounded retention maintenance stopped: protection state is unresolved: {reason}"
            ),
        }
    }
}

impl std::error::Error for BoundedRetentionError {}

impl From<StoreError> for BoundedRetentionError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

enum ProtectionGate {
    Clear,
    Protected,
    Unresolved(String),
}

/// Advances at most one bounded maintenance batch for one scheduling
/// opportunity after verifying saved tasks, pending requests, and pinned
/// evidence are clear. Protected evidence is preserved; unresolved protection
/// fails closed.
pub fn advance_bounded_retention_maintenance(
    store: &mut Store,
    database: &Path,
) -> Result<BoundedRetentionOutcome, BoundedRetentionError> {
    let automatic = store.automatic_retention_status()?;
    let active_job = store
        .retention_maintenance_status()?
        .is_some_and(|status| status.state == RetentionMaintenanceState::Active);
    if automatic
        .policy
        .and_then(|policy| policy.max_age_ns)
        .is_none()
        && !active_job
    {
        return Ok(BoundedRetentionOutcome::Idle);
    }
    match protection_gate(store, database) {
        ProtectionGate::Protected => return Ok(BoundedRetentionOutcome::Protected),
        ProtectionGate::Unresolved(reason) => {
            return Err(BoundedRetentionError::ProtectionUnresolved(reason));
        }
        ProtectionGate::Clear => {}
    }
    let step = store.advance_current_retention_maintenance()?;
    if step.processed_batch {
        Ok(BoundedRetentionOutcome::Advanced(step))
    } else {
        Ok(BoundedRetentionOutcome::Idle)
    }
}

fn protection_gate(store: &Store, database: &Path) -> ProtectionGate {
    match saved_task_protection(database) {
        ProtectionGate::Clear => {}
        other => return other,
    }
    match pending_request_protection(store) {
        ProtectionGate::Clear => {}
        other => return other,
    }
    pinned_evidence_protection(store, database)
}

fn saved_task_protection(database: &Path) -> ProtectionGate {
    let ledger = match WorkspaceLedger::open(database) {
        Ok(ledger) => ledger,
        Err(error) => {
            return ProtectionGate::Unresolved(format!(
                "saved-task ledger could not be opened: {error}"
            ));
        }
    };
    match ledger.list_tasks_including_archived(1, None, true) {
        Ok(page) if page.items.is_empty() => ProtectionGate::Clear,
        Ok(_) => ProtectionGate::Protected,
        Err(error) => {
            ProtectionGate::Unresolved(format!("saved-task ledger could not be verified: {error}"))
        }
    }
}

fn pending_request_protection(store: &Store) -> ProtectionGate {
    let snapshot = match store.query_observations(&ObservationQuery::latest(1)) {
        Ok(page) => page.snapshot_id,
        Err(error) => {
            return ProtectionGate::Unresolved(format!(
                "pending-request snapshot is unavailable: {error}"
            ));
        }
    };
    let mut after = None::<RequestCursor>;
    for _ in 0..PENDING_PROTECTION_MAX_PAGES {
        let request = RequestQuery {
            source_id: None,
            session_id: None,
            snapshot_id: Some(snapshot),
            after: after.clone(),
            limit: PENDING_PROTECTION_PAGE_LIMIT,
        };
        let page = match store.query_pending_requests(&request, None) {
            Ok(Some(page)) => page,
            Ok(None) => {
                return ProtectionGate::Unresolved(
                    "pending-request index is not ready for this snapshot".into(),
                );
            }
            Err(error) => {
                return ProtectionGate::Unresolved(format!(
                    "pending-request protection could not be read: {error}"
                ));
            }
        };
        if page.snapshot_id != snapshot {
            return ProtectionGate::Unresolved(
                "pending-request snapshot changed during verification".into(),
            );
        }
        if !page.pending.is_empty() {
            return ProtectionGate::Protected;
        }
        if page.partial {
            return ProtectionGate::Unresolved("pending-request protection is partial".into());
        }
        match page.next {
            Some(next) => {
                if after.as_ref() == Some(&next) {
                    return ProtectionGate::Unresolved(
                        "pending-request pagination did not advance".into(),
                    );
                }
                after = Some(next);
            }
            None => return ProtectionGate::Clear,
        }
    }
    ProtectionGate::Unresolved("pending-request protection exceeded its page budget".into())
}

fn pinned_evidence_protection(store: &Store, database: &Path) -> ProtectionGate {
    let canonical = match fs::canonicalize(database) {
        Ok(path) => path,
        Err(error) => {
            return ProtectionGate::Unresolved(format!(
                "history path could not be resolved for pinned-evidence verification: {error}"
            ));
        }
    };
    let mut sidecar = canonical.into_os_string();
    sidecar.push(".workspace.sqlite");
    let sidecar = PathBuf::from(sidecar);
    let metadata = match fs::symlink_metadata(&sidecar) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ProtectionGate::Clear;
        }
        Err(error) => {
            return ProtectionGate::Unresolved(format!(
                "pinned-evidence sidecar metadata is unavailable: {error}"
            ));
        }
    };
    if !metadata.file_type().is_file() {
        return ProtectionGate::Unresolved("pinned-evidence sidecar is not a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
            return ProtectionGate::Unresolved(
                "pinned-evidence sidecar does not have a private file mode".into(),
            );
        }
    }
    let connection = match rusqlite::Connection::open_with_flags(
        &sidecar,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ) {
        Ok(connection) => connection,
        Err(error) => {
            return ProtectionGate::Unresolved(format!(
                "pinned-evidence sidecar could not be opened: {error}"
            ));
        }
    };
    let _ = connection.busy_timeout(Duration::from_millis(500));
    let table_count: Result<i64, rusqlite::Error> = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_schema
         WHERE type = 'table' AND name LIKE 'agenturm_e07_%'",
        [],
        |row| row.get(0),
    );
    match table_count {
        Ok(0) => return ProtectionGate::Clear,
        Ok(_) => {}
        Err(error) => {
            return ProtectionGate::Unresolved(format!(
                "pinned-evidence sidecar could not be read: {error}"
            ));
        }
    }
    if let Err(error) = validate_protection_schema(&connection) {
        return ProtectionGate::Unresolved(format!(
            "evidence protection schema is unrecognized: {error}"
        ));
    }
    let expected_identity = match store.history_identity() {
        Ok(identity) => identity,
        Err(error) => {
            return ProtectionGate::Unresolved(format!(
                "history identity is unavailable for pinned-evidence verification: {error}"
            ));
        }
    };
    let meta: Result<Option<(String, i64)>, rusqlite::Error> = connection
        .query_row(
            "SELECT history_identity, schema_version
             FROM agenturm_e07_protection_meta WHERE singleton = 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        });
    let (history_identity, schema_version) = match meta {
        Ok(Some(meta)) => meta,
        Ok(None) => {
            return ProtectionGate::Unresolved("evidence protection metadata is missing".into());
        }
        Err(error) => {
            return ProtectionGate::Unresolved(format!(
                "evidence protection metadata could not be read: {error}"
            ));
        }
    };
    if schema_version != 1
        || !valid_history_identity(&history_identity)
        || history_identity != expected_identity
    {
        return ProtectionGate::Unresolved(
            "evidence protection metadata does not match this archive".into(),
        );
    }
    let foreign_pins: Result<i64, rusqlite::Error> = connection.query_row(
        "SELECT COUNT(*) FROM agenturm_e07_evidence_pins
         WHERE history_identity IS NOT ?1",
        [&history_identity],
        |row| row.get(0),
    );
    match foreign_pins {
        Ok(0) => {}
        Ok(_) => {
            return ProtectionGate::Unresolved(
                "evidence protection ledger contains foreign pins".into(),
            );
        }
        Err(error) => {
            return ProtectionGate::Unresolved(format!(
                "evidence protection ledger could not be verified: {error}"
            ));
        }
    }
    let pins: Result<i64, rusqlite::Error> = connection.query_row(
        "SELECT COUNT(*) FROM agenturm_e07_evidence_pins WHERE history_identity = ?1",
        [&history_identity],
        |row| row.get(0),
    );
    match pins {
        Ok(0) => ProtectionGate::Clear,
        Ok(count) if count <= MAX_PROTECTION_PINS as i64 => ProtectionGate::Protected,
        Ok(_) => ProtectionGate::Unresolved("evidence protection pin limit exceeded".into()),
        Err(error) => ProtectionGate::Unresolved(format!(
            "evidence protection pins could not be verified: {error}"
        )),
    }
}

fn valid_history_identity(identity: &str) -> bool {
    identity.len() == 32
        && identity
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AutomaticRetentionPolicy, CommitOutcome, ObservationBatch, ObservationIdentity,
        ObservationKind, StoredObservation, StoredScope,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static UNIQUE: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "agenturm-bounded-retention-{tag}-{}-{}",
                std::process::id(),
                UNIQUE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn db(&self) -> PathBuf {
            self.0.join("history.sqlite")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn observation(event_id: &str, session_id: &str, timestamp: u64) -> StoredObservation {
        StoredObservation {
            event_id: event_id.into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(session_id.into()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::SessionStarted,
        }
    }

    #[test]
    fn fails_closed_when_pending_request_index_is_not_ready() {
        let scratch = Scratch::new("pending-index-unready");
        let db = scratch.db();
        let mut store = Store::open_collector(&db).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let day = 24 * 60 * 60 * 1_000_000_000u64;
        let batch = ObservationBatch::new_deterministic(
            "harness.fixture",
            None,
            "ingest-1",
            vec![observation("old-0", "session-0", now - 60 * day)],
        )
        .unwrap();
        assert!(matches!(
            store.commit_batch(&batch).unwrap(),
            CommitOutcome::Committed { inserted: 1 }
        ));
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(30 * day),
            })
            .unwrap();
        store
            .connection
            .execute(
                "UPDATE agenturm_request_index_state SET ready = 0 WHERE singleton = 1",
                [],
            )
            .unwrap();

        match advance_bounded_retention_maintenance(&mut store, &db) {
            Err(BoundedRetentionError::ProtectionUnresolved(reason)) => {
                assert_eq!(
                    reason,
                    "pending-request index is not ready for this snapshot"
                );
            }
            other => panic!("expected unresolved protection, got {other:?}"),
        }
        let observations: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(observations, 1);
        assert!(store.retention_maintenance_status().unwrap().is_none());
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            0
        );
    }
}
