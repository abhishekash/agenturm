//! Administrative broker operations. Request data never selects a path.

use agenturm_kernel::ExtensionId;
use agenturm_store::{
    AutomaticRetentionPolicy, AutomaticRetentionStatus, BoundedRetentionError,
    BoundedRetentionOutcome, ContentGrantScope, ContentKind, RetentionOutcome, Store, StoreError,
    advance_bounded_retention_maintenance,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Role(u8);

#[allow(non_upper_case_globals)]
impl Role {
    pub(crate) const Collector: Self = Self(1 << 0);
    pub(crate) const Reader: Self = Self(1 << 1);
    pub(crate) const GrantAdministrator: Self = Self(1 << 2);
    pub(crate) const Maintenance: Self = Self(1 << 3);

    pub(crate) const fn none() -> Self {
        Self(0)
    }

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(crate) fn allows(self, role: Self) -> bool {
        self.0 & role.0 != 0
    }

    pub(crate) fn reads_history(self) -> bool {
        self.allows(Self::Collector) || self.allows(Self::Reader)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GrantBinding {
    pub source_id: ExtensionId,
    pub kind: ContentKind,
    pub source_fingerprint: [u8; 32],
}

impl From<&ContentGrantScope> for GrantBinding {
    fn from(scope: &ContentGrantScope) -> Self {
        Self {
            source_id: scope.source_id().clone(),
            kind: scope.kind(),
            source_fingerprint: scope.source_fingerprint(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GrantStatus {
    /// No epoch means the exact binding lacks current approval.
    pub epoch: Option<i64>,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackupReceipt {
    /// Server-assigned filename inside the broker's private backup root.
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AdminRequest {
    CheckGrant { binding: GrantBinding },
    ApproveGrant { binding: GrantBinding },
    RevokeGrant { binding: GrantBinding },
    PruneBefore { cutoff_unix_ns: u64 },
    GetRetentionPolicy {},
    SetRetentionPolicy { policy: AutomaticRetentionPolicy },
    ApplyRetentionPolicy {},
    Backup {},
    CheckIntegrity {},
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AdminReply {
    Grant { status: GrantStatus },
    Revoked { changed: bool },
    Pruned { outcome: RetentionOutcome },
    RetentionPolicy { status: AutomaticRetentionStatus },
    RetentionApplied { outcome: Option<RetentionOutcome> },
    BackedUp { receipt: BackupReceipt },
    IntegrityPassed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminFailure {
    Unauthorized,
    InvalidRequest,
    Unavailable,
    IntegrityFailed,
    ProtectionUnresolved(String),
}

#[allow(dead_code)]
pub(crate) fn dispatch(
    store: &mut Store,
    allowed: &BTreeSet<ExtensionId>,
    role: Role,
    request: AdminRequest,
    backup_directory: Option<&Path>,
) -> Result<AdminReply, AdminFailure> {
    dispatch_with_history(store, allowed, role, request, backup_directory, None)
}

pub(crate) fn dispatch_with_history(
    store: &mut Store,
    allowed: &BTreeSet<ExtensionId>,
    role: Role,
    request: AdminRequest,
    backup_directory: Option<&Path>,
    history_path: Option<&Path>,
) -> Result<AdminReply, AdminFailure> {
    let permitted = match &request {
        AdminRequest::CheckGrant { binding } => {
            (role.reads_history() || role.allows(Role::GrantAdministrator))
                && allowed.contains(&binding.source_id)
        }
        AdminRequest::ApproveGrant { binding } | AdminRequest::RevokeGrant { binding } => {
            role.allows(Role::GrantAdministrator) && allowed.contains(&binding.source_id)
        }
        AdminRequest::GetRetentionPolicy {} => {
            role.reads_history() || role.allows(Role::Maintenance)
        }
        AdminRequest::PruneBefore { .. }
        | AdminRequest::SetRetentionPolicy { .. }
        | AdminRequest::ApplyRetentionPolicy {}
        | AdminRequest::Backup {}
        | AdminRequest::CheckIntegrity {} => role.allows(Role::Maintenance),
    };
    if !permitted {
        return Err(AdminFailure::Unauthorized);
    }

    match request {
        AdminRequest::CheckGrant { binding } => {
            let grant = store
                .current_content_grant(&binding.scope())
                .map_err(failure)?;
            Ok(AdminReply::Grant {
                status: GrantStatus {
                    epoch: grant.map(|grant| grant.epoch()),
                },
            })
        }
        AdminRequest::ApproveGrant { binding } => {
            let grant = store.grant_content(&binding.scope()).map_err(failure)?;
            Ok(AdminReply::Grant {
                status: GrantStatus {
                    epoch: Some(grant.epoch()),
                },
            })
        }
        AdminRequest::RevokeGrant { binding } => {
            let changed = store
                .revoke_bound_content(&binding.scope())
                .map_err(failure)?;
            Ok(AdminReply::Revoked { changed })
        }
        AdminRequest::PruneBefore { cutoff_unix_ns } => {
            let outcome = store
                .prune_observations_before(cutoff_unix_ns)
                .map_err(failure)?;
            Ok(AdminReply::Pruned { outcome })
        }
        AdminRequest::GetRetentionPolicy {} => Ok(AdminReply::RetentionPolicy {
            status: store.automatic_retention_status().map_err(failure)?,
        }),
        AdminRequest::SetRetentionPolicy { policy } => {
            store.set_automatic_retention(policy).map_err(failure)?;
            Ok(AdminReply::RetentionPolicy {
                status: store.automatic_retention_status().map_err(failure)?,
            })
        }
        AdminRequest::ApplyRetentionPolicy {} => {
            let history_path = history_path.ok_or(AdminFailure::Unavailable)?;
            let outcome = match advance_bounded_retention_maintenance(store, history_path) {
                Ok(BoundedRetentionOutcome::Advanced(step)) => {
                    step.cutoff_unix_ns.map(|cutoff_unix_ns| RetentionOutcome {
                        cutoff_unix_ns,
                        removed_observations: step.removed_observations,
                        minimum_snapshot_id: step.minimum_snapshot_id,
                    })
                }
                Ok(BoundedRetentionOutcome::Idle | BoundedRetentionOutcome::Protected) => None,
                Err(BoundedRetentionError::Store(error)) => return Err(failure(error)),
                Err(BoundedRetentionError::ProtectionUnresolved(reason)) => {
                    return Err(AdminFailure::ProtectionUnresolved(reason));
                }
            };
            Ok(AdminReply::RetentionApplied { outcome })
        }
        AdminRequest::Backup {} => {
            let directory = backup_directory.ok_or(AdminFailure::Unavailable)?;
            let receipt = backup(store, directory)?;
            Ok(AdminReply::BackedUp { receipt })
        }
        AdminRequest::CheckIntegrity {} => match store.check_history_integrity() {
            Ok(()) => Ok(AdminReply::IntegrityPassed),
            Err(StoreError::Invalid(_)) => Err(AdminFailure::IntegrityFailed),
            Err(_) => Err(AdminFailure::Unavailable),
        },
    }
}

impl GrantBinding {
    fn scope(self) -> ContentGrantScope {
        ContentGrantScope::new(self.source_id, self.kind, self.source_fingerprint)
    }
}

fn failure(error: StoreError) -> AdminFailure {
    match error {
        StoreError::Invalid(_) => AdminFailure::InvalidRequest,
        _ => AdminFailure::Unavailable,
    }
}

fn backup(store: &Store, directory: &Path) -> Result<BackupReceipt, AdminFailure> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AdminFailure::Unavailable)?;
    let name = format!(
        "history-{:032x}-{:08x}-{:016x}.sqlite",
        now.as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    store
        .backup_to(directory.join(&name))
        .map_err(|_| AdminFailure::Unavailable)?;
    Ok(BackupReceipt { name })
}

pub(crate) fn valid_backup_name(name: &str) -> bool {
    let Some(segments) = name
        .strip_prefix("history-")
        .and_then(|name| name.strip_suffix(".sqlite"))
    else {
        return false;
    };
    let mut segments = segments.split('-');
    [32, 8, 16].into_iter().all(|len| {
        segments.next().is_some_and(|part| {
            part.len() == len
                && part
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    }) && segments.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{ObservationQuery, ObservationStore};
    use agenturm_store::{
        CommitOutcome, ObservationBatch, ObservationIdentity, ObservationKind, StoredObservation,
        StoredScope,
    };
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::path::PathBuf;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            Self(crate::unix::test_support::temp_root("broker-admin"))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn binding(source: &str, fingerprint: u8) -> GrantBinding {
        GrantBinding {
            source_id: ExtensionId::parse(source).unwrap(),
            kind: ContentKind::PiUserText,
            source_fingerprint: [fingerprint; 32],
        }
    }

    fn install_empty_protection_schema(db: &std::path::Path, store: &Store) {
        let workspace = agenturm_store::WorkspaceLedger::open(db).unwrap();
        let task = workspace
            .create_task(None, "Synthetic fixture initialization", "fixture only")
            .unwrap();
        assert!(workspace.delete_task(task.id).unwrap());
        drop(workspace);
        let identity = store.history_identity().unwrap();
        let sidecar = std::path::PathBuf::from(format!("{}.workspace.sqlite", db.display()));
        let connection = rusqlite::Connection::open(sidecar).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE agenturm_e07_protection_meta (
                    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                    history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                    schema_version INTEGER NOT NULL CHECK (schema_version = 1)
                 );
                 CREATE TABLE agenturm_e07_evidence_pins (
                    pin_id INTEGER PRIMARY KEY AUTOINCREMENT,
                    history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                    source_id TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    worker_key TEXT NOT NULL,
                    turn_key TEXT NOT NULL,
                    event_id TEXT NOT NULL,
                    revision INTEGER NOT NULL CHECK (revision >= 0 AND revision <= 4294967295),
                    history_sequence INTEGER NOT NULL CHECK (history_sequence > 0),
                    event_digest BLOB NOT NULL CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
                    created_at_unix_ns INTEGER NOT NULL CHECK (created_at_unix_ns > 0),
                    UNIQUE(history_identity, source_id, session_id, worker_key, turn_key, event_id, revision)
                 );
                 CREATE INDEX agenturm_e07_evidence_pins_by_scope
                    ON agenturm_e07_evidence_pins(history_identity, source_id, session_id, worker_key, turn_key);",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO agenturm_e07_protection_meta VALUES (1, ?1, 1)",
                [identity],
            )
            .unwrap();
    }

    #[test]
    fn automatic_retention_reads_are_separate_from_maintenance_authority() {
        let fixture = Fixture::new();
        let history = fixture.0.join("history.sqlite");
        let mut store = Store::open_collector(&history).unwrap();
        install_empty_protection_schema(&history, &store);
        let allowed = BTreeSet::from([ExtensionId::parse("harness.pi").unwrap()]);
        let policy = AutomaticRetentionPolicy {
            max_age_ns: Some(1_000),
        };
        for role in [Role::Reader, Role::Collector, Role::GrantAdministrator] {
            assert!(matches!(
                dispatch(
                    &mut store,
                    &allowed,
                    role,
                    AdminRequest::SetRetentionPolicy { policy },
                    None
                ),
                Err(AdminFailure::Unauthorized)
            ));
            assert!(matches!(
                dispatch(
                    &mut store,
                    &allowed,
                    role,
                    AdminRequest::ApplyRetentionPolicy {},
                    None
                ),
                Err(AdminFailure::Unauthorized)
            ));
        }
        assert!(store.automatic_retention_status().unwrap().policy.is_none());
        assert!(matches!(
            dispatch(
                &mut store,
                &allowed,
                Role::Maintenance,
                AdminRequest::SetRetentionPolicy { policy },
                None
            ),
            Ok(AdminReply::RetentionPolicy { .. })
        ));
        for role in [Role::Reader, Role::Collector, Role::Maintenance] {
            assert!(matches!(dispatch(&mut store, &allowed, role,
                AdminRequest::GetRetentionPolicy {}, None),
                Ok(AdminReply::RetentionPolicy { status }) if status.policy == Some(policy) && status.cutoff_unix_ns == 0));
        }
        assert!(matches!(
            dispatch(
                &mut store,
                &allowed,
                Role::GrantAdministrator,
                AdminRequest::GetRetentionPolicy {},
                None
            ),
            Err(AdminFailure::Unauthorized)
        ));
        assert!(matches!(
            dispatch_with_history(
                &mut store,
                &allowed,
                Role::Maintenance,
                AdminRequest::ApplyRetentionPolicy {},
                None,
                Some(&history)
            ),
            Ok(AdminReply::RetentionApplied { outcome: Some(_) })
        ));
        assert!(store.automatic_retention_status().unwrap().cutoff_unix_ns > 0);
        dispatch(
            &mut store,
            &allowed,
            Role::Maintenance,
            AdminRequest::SetRetentionPolicy {
                policy: AutomaticRetentionPolicy { max_age_ns: None },
            },
            None,
        )
        .unwrap();
        assert!(matches!(
            dispatch_with_history(
                &mut store,
                &allowed,
                Role::Maintenance,
                AdminRequest::ApplyRetentionPolicy {},
                None,
                Some(&history)
            ),
            Ok(AdminReply::RetentionApplied { outcome: None })
        ));
    }

    #[test]
    fn bounded_retention_admin_applies_one_batch_and_respects_protection() {
        let fixture = Fixture::new();
        let history = fixture.0.join("history.sqlite");
        let mut store = Store::open_collector(&history).unwrap();
        install_empty_protection_schema(&history, &store);
        let allowed = BTreeSet::from([ExtensionId::parse("harness.pi").unwrap()]);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let old = now - 60 * 86_400_000_000_000;
        for chunk in 0..13 {
            let start = chunk * 100;
            let count = (1201 - start).min(100);
            let rows: Vec<agenturm_kernel::Observation> = (0..count)
                .map(|offset| agenturm_kernel::Observation {
                    harness_id: ExtensionId::parse("harness.pi").unwrap(),
                    event_id: format!("event-{}", start + offset),
                    revision: 0,
                    identity: agenturm_kernel::ObservationIdentity::session("bounded-session"),
                    observed_at_unix_ns: old + offset as u64,
                    kind: agenturm_kernel::ObservationKind::SessionStarted,
                })
                .collect();
            let expected = store.source_cursor("harness.pi").unwrap();
            let next = format!("cursor-{}", chunk + 1);
            store
                .commit("harness.pi", expected.as_deref(), &next, &rows)
                .unwrap();
        }
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(30 * 86_400_000_000_000),
            })
            .unwrap();
        assert!(matches!(
            dispatch(
                &mut store,
                &allowed,
                Role::Maintenance,
                AdminRequest::ApplyRetentionPolicy {},
                None
            ),
            Err(AdminFailure::Unavailable)
        ));
        let first = dispatch_with_history(
            &mut store,
            &allowed,
            Role::Maintenance,
            AdminRequest::ApplyRetentionPolicy {},
            None,
            Some(&history),
        );
        assert!(matches!(
            first,
            Ok(AdminReply::RetentionApplied { outcome: Some(_) })
        ));
        let status = store.retention_maintenance_status().unwrap().unwrap();
        assert_eq!(
            status.state,
            agenturm_store::RetentionMaintenanceState::Active
        );
        assert_eq!(status.batches_committed, 1);
        assert_eq!(status.removed_observations, 500);
        assert_eq!(store.observations().unwrap().len(), 701);

        let ledger = agenturm_store::WorkspaceLedger::open(&history).unwrap();
        ledger
            .create_task(None, "Save evidence", "Keep old records")
            .unwrap();
        drop(ledger);
        let protected = dispatch_with_history(
            &mut store,
            &allowed,
            Role::Maintenance,
            AdminRequest::ApplyRetentionPolicy {},
            None,
            Some(&history),
        );
        assert!(matches!(
            protected,
            Ok(AdminReply::RetentionApplied { outcome: None })
        ));
        assert_eq!(store.observations().unwrap().len(), 701);
        assert_eq!(
            store
                .retention_maintenance_status()
                .unwrap()
                .unwrap()
                .batches_committed,
            1
        );
    }

    #[test]
    fn bounded_retention_admin_preserves_unresolved_protection_reason() {
        let fixture = Fixture::new();
        let history = fixture.0.join("history.sqlite");
        let mut store = Store::open_collector(&history).unwrap();
        let allowed = BTreeSet::from([ExtensionId::parse("harness.pi").unwrap()]);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let old = now - 60 * 86_400_000_000_000;
        let rows: Vec<agenturm_kernel::Observation> = (0..5)
            .map(|offset| agenturm_kernel::Observation {
                harness_id: ExtensionId::parse("harness.pi").unwrap(),
                event_id: format!("event-{offset}"),
                revision: 0,
                identity: agenturm_kernel::ObservationIdentity::session("unresolved-session"),
                observed_at_unix_ns: old + offset as u64,
                kind: agenturm_kernel::ObservationKind::SessionStarted,
            })
            .collect();
        let expected = store.source_cursor("harness.pi").unwrap();
        store
            .commit("harness.pi", expected.as_deref(), "cursor-0", &rows)
            .unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(30 * 86_400_000_000_000),
            })
            .unwrap();
        let mut sidecar = history.as_os_str().to_os_string();
        sidecar.push(".workspace.sqlite");
        let sidecar = PathBuf::from(sidecar);
        fs::write(&sidecar, b"not a sqlite workspace sidecar").unwrap();
        fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600)).unwrap();

        let result = dispatch_with_history(
            &mut store,
            &allowed,
            Role::Maintenance,
            AdminRequest::ApplyRetentionPolicy {},
            None,
            Some(&history),
        );
        let Err(AdminFailure::ProtectionUnresolved(reason)) = result else {
            panic!("expected unresolved protection failure, got {result:?}");
        };
        assert!(reason.contains("saved-task ledger"), "{reason}");
        let encoded =
            serde_json::to_string(&AdminFailure::ProtectionUnresolved(reason.clone())).unwrap();
        let decoded: AdminFailure = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, AdminFailure::ProtectionUnresolved(reason));
        assert_eq!(store.observations().unwrap().len(), 5);
        assert!(store.retention_maintenance_status().unwrap().is_none());
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            0
        );
    }

    #[test]
    fn grant_checks_are_source_bound_and_mutations_require_grant_admin() {
        let fixture = Fixture::new();
        let mut store = Store::open_collector(fixture.0.join("history.sqlite")).unwrap();
        let approved = binding("harness.pi", 1);
        let replacement = binding("harness.pi", 2);
        let allowed = BTreeSet::from([approved.source_id.clone()]);
        let mut apply = |role, request| dispatch(&mut store, &allowed, role, request, None);
        assert!(matches!(
            apply(
                Role::Collector,
                AdminRequest::ApproveGrant {
                    binding: approved.clone()
                }
            ),
            Err(AdminFailure::Unauthorized)
        ));
        assert!(matches!(
            apply(
                Role::GrantAdministrator,
                AdminRequest::ApproveGrant {
                    binding: binding("harness.other", 1)
                }
            ),
            Err(AdminFailure::Unauthorized)
        ));
        let approve = |binding: &GrantBinding| AdminRequest::ApproveGrant {
            binding: binding.clone(),
        };
        let check = |binding: &GrantBinding| AdminRequest::CheckGrant {
            binding: binding.clone(),
        };
        let revoke = |binding: &GrantBinding| AdminRequest::RevokeGrant {
            binding: binding.clone(),
        };
        assert!(matches!(
            apply(Role::GrantAdministrator, approve(&approved)),
            Ok(AdminReply::Grant {
                status: GrantStatus { epoch: Some(1) }
            })
        ));
        assert!(matches!(
            apply(Role::Reader, check(&approved)),
            Ok(AdminReply::Grant {
                status: GrantStatus { epoch: Some(1) }
            })
        ));
        assert!(matches!(
            apply(Role::Reader, check(&replacement)),
            Ok(AdminReply::Grant {
                status: GrantStatus { epoch: None }
            })
        ));
        assert!(matches!(
            apply(Role::Reader, revoke(&approved)),
            Err(AdminFailure::Unauthorized)
        ));
        assert!(matches!(
            apply(Role::GrantAdministrator, approve(&replacement)),
            Ok(AdminReply::Grant {
                status: GrantStatus { epoch: Some(2) }
            })
        ));
        assert!(matches!(
            apply(Role::GrantAdministrator, revoke(&approved)),
            Ok(AdminReply::Revoked { changed: false })
        ));
        assert!(matches!(
            apply(Role::Reader, check(&replacement)),
            Ok(AdminReply::Grant {
                status: GrantStatus { epoch: Some(2) }
            })
        ));
        assert!(matches!(
            apply(Role::GrantAdministrator, revoke(&replacement)),
            Ok(AdminReply::Revoked { changed: true })
        ));
        assert!(matches!(
            apply(Role::Reader, check(&replacement)),
            Ok(AdminReply::Grant {
                status: GrantStatus { epoch: None }
            })
        ));
    }

    #[test]
    fn maintenance_keeps_replay_and_backup_restores_with_fresh_approvals() {
        use crate::native_read::ReadFailure;
        use crate::native_store::{
            NativeOperation, NativeReply, NativeSelection, WorkspaceSelection,
        };
        use agenturm_store::{SessionQuery, WorkspaceAnchor};

        let fixture = Fixture::new();
        let history = fixture.0.join("history.sqlite");
        let directory = fixture.0.join("backups");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .unwrap();
        let approved = binding("harness.pi", 1);
        let allowed = BTreeSet::from([approved.source_id.clone()]);
        let mut store = Store::open_collector(&history).unwrap();
        let identity = store.ensure_history_identity().unwrap();
        assert_eq!(store.ensure_history_identity().unwrap(), identity);
        store.grant_content(&approved.clone().scope()).unwrap();
        let batch = ObservationBatch::new_deterministic(
            approved.source_id.as_str(),
            None,
            "cursor-1",
            vec![StoredObservation {
                event_id: "event-1".into(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-1".into()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 1,
                kind: ObservationKind::SessionStarted,
            }],
        )
        .unwrap();
        store.commit_batch(&batch).unwrap();
        let snapshot = store.observation_page(10).unwrap().snapshot_id;
        let stale = "0".repeat(32);
        let anchor = WorkspaceAnchor {
            harness_id: approved.source_id.clone(),
            session_id: "session-1".into(),
            worker_id: None,
            turn_id: None,
        };
        let mut read = |role, operation| {
            crate::native_store::dispatch(&mut store, &allowed, role, operation, None, None)
        };
        assert!(matches!(
            read(
                Role::Reader,
                NativeOperation::CheckWorkspace {
                    history_identity: identity.clone(),
                    anchor: anchor.clone(),
                    selection: WorkspaceSelection::Event {
                        event_id: "event-1".into(),
                        revision: 0
                    },
                }
            ),
            NativeReply::Workspace(Ok(true))
        ));
        assert!(matches!(
            read(
                Role::Reader,
                NativeOperation::CheckWorkspace {
                    history_identity: stale.clone(),
                    anchor: anchor.clone(),
                    selection: WorkspaceSelection::Anchor {},
                }
            ),
            NativeReply::Workspace(Err(ReadFailure::HistoryReplaced))
        ));
        assert!(matches!(
            read(
                Role::Reader,
                NativeOperation::QueryHistory {
                    query: ObservationQuery::latest(10),
                    selection: NativeSelection::Observations,
                    expected_history_identity: Some(stale.clone()),
                }
            ),
            NativeReply::History(Err(ReadFailure::HistoryReplaced))
        ));
        assert!(matches!(
            read(
                Role::Reader,
                NativeOperation::QuerySessions {
                    query: SessionQuery::latest(10),
                    expected_history_identity: Some(stale),
                }
            ),
            NativeReply::Sessions(Err(ReadFailure::HistoryReplaced))
        ));
        assert!(matches!(
            read(
                Role::Maintenance,
                NativeOperation::HistoryIdentity {
                    expected_history_identity: None
                }
            ),
            NativeReply::Identity(Err(ReadFailure::Unauthorized))
        ));
        assert!(matches!(
            read(
                Role::Reader,
                NativeOperation::Admit {
                    batch: batch.clone()
                }
            ),
            NativeReply::Admission(Err(crate::native_admission::AdmissionFailure::Unauthorized))
        ));
        let prune = || AdminRequest::PruneBefore { cutoff_unix_ns: 2 };
        let mut apply =
            |role, request| dispatch(&mut store, &allowed, role, request, Some(&directory));
        assert!(matches!(
            apply(Role::GrantAdministrator, prune()),
            Err(AdminFailure::Unauthorized)
        ));
        assert!(matches!(
            apply(Role::Reader, AdminRequest::Backup {}),
            Err(AdminFailure::Unauthorized)
        ));
        assert!(matches!(
            apply(Role::Maintenance, AdminRequest::CheckIntegrity {}),
            Ok(AdminReply::IntegrityPassed)
        ));
        let Ok(AdminReply::BackedUp { receipt }) =
            apply(Role::Maintenance, AdminRequest::Backup {})
        else {
            panic!("expected verified backup receipt");
        };
        let path = directory.join(&receipt.name);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        let detached = Store::open_read_only(path).unwrap();
        assert_eq!(detached.history_identity().unwrap(), identity);
        let backup_snapshot = detached.observation_page(10).unwrap().snapshot_id;
        assert_eq!(backup_snapshot.watermark(), snapshot.watermark());
        assert_ne!(backup_snapshot.incarnation(), snapshot.incarnation());
        assert!(
            detached
                .query_observations(&ObservationQuery {
                    snapshot_id: Some(snapshot),
                    ..ObservationQuery::latest(10)
                })
                .is_err()
        );
        assert!(
            detached
                .current_content_grant(&approved.scope())
                .unwrap()
                .is_none()
        );
        assert!(
            matches!(apply(Role::Maintenance, prune()), Ok(AdminReply::Pruned { outcome }) if outcome.removed_observations == 1)
        );
        assert_eq!(
            store.source_cursor("harness.pi").unwrap().as_deref(),
            Some("cursor-1")
        );
        assert_eq!(store.commit_batch(&batch).unwrap(), CommitOutcome::Replay);
        assert!(matches!(
            store.query_observations(&ObservationQuery {
                snapshot_id: Some(snapshot),
                ..ObservationQuery::latest(10)
            }),
            Err(StoreError::ExpiredHistorySnapshot { .. })
        ));
        drop(store);
        let mut reopened = Store::open_collector(history).unwrap();
        assert_eq!(reopened.ensure_history_identity().unwrap(), identity);
        let mut fresh = Store::open_collector(fixture.0.join("another.sqlite")).unwrap();
        assert_ne!(fresh.ensure_history_identity().unwrap(), identity);
    }
}
