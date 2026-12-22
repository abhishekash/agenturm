#![cfg(any(target_os = "linux", target_os = "macos"))]

use agenturm_kernel::{ExtensionId, ObservationQuery};
use agenturm_store::v2_receipts::AdmissionOutcome;
use agenturm_store::{
    CommitOutcome, CompactContentGrant, CompactStore, ContentGrantScope, ContentKind,
    EvidenceOwner, ObservationBatch, ObservationIdentity, ObservationKind, Store, StoreError,
    StoredObservation, StoredScope, WorkspaceAnchor, WorkspaceLedger,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn cli_workbench_backup_and_restore_leave_history_only_backup_available() {
    let scratch = Scratch::new();
    let db = scratch.0.join("live.sqlite");
    let _collector = Store::open_collector(&db).unwrap();
    let task = WorkspaceLedger::open(&db)
        .unwrap()
        .create_task(None, "Saved follow-up", "Workspace note")
        .unwrap();
    let standalone = scratch.0.join("standalone.sqlite");
    checked(run([
        "backup",
        "--db",
        path(&db),
        "--output",
        path(&standalone),
    ]));
    let reader = Store::open_read_only(&standalone).unwrap();
    reader.check_history_integrity().unwrap();
    assert!(
        WorkspaceLedger::open(&standalone)
            .unwrap()
            .list_tasks(1, None)
            .unwrap()
            .items
            .is_empty()
    );

    let bundle = scratch.0.join("bundle");
    let restored = scratch.0.join("restored");
    checked(run([
        "backup",
        "--bundle",
        path(&bundle),
        "--db",
        path(&db),
    ]));
    let output = checked(run([
        "restore",
        "--output",
        path(&restored),
        "--bundle",
        path(&bundle),
    ]));
    let restored_db = restored.join("history.sqlite");
    assert!(output.contains(path(&restored_db)));
    let restored_reader = Store::open_read_only(&restored_db).unwrap();
    restored_reader.check_history_integrity().unwrap();
    assert_eq!(
        WorkspaceLedger::open(&restored_db)
            .unwrap()
            .list_tasks(1, None)
            .unwrap()
            .items,
        [task],
    );
    let conflict = run([
        "restore",
        "--bundle",
        path(&bundle),
        "--output",
        path(&restored),
    ]);
    assert!(!conflict.status.success());
    assert_eq!(
        run([
            "backup",
            "--db",
            path(&db),
            "--output",
            path(&standalone),
            "--bundle",
            path(&bundle)
        ])
        .status
        .code(),
        Some(2)
    );
}

#[test]
fn cli_workspace_bundle_round_trip_preserves_scoped_history_links_cursors_and_identity() {
    let scratch = Scratch::new();
    let db = scratch.0.join("live.sqlite");
    let mut collector = Store::open_collector(&db).unwrap();
    let identity = collector.history_identity().unwrap();
    let pi = commit_observation(
        &mut collector,
        "harness.pi",
        None,
        "cursor-pi",
        "event-pi",
        "session-pi",
        1,
    );
    let kiro = commit_observation(
        &mut collector,
        "harness.kiro",
        None,
        "cursor-kiro",
        "event-kiro",
        "session-kiro",
        2,
    );
    let workspace = WorkspaceLedger::open(&db).unwrap();
    let created = workspace
        .create_task(Some(&pi), "Recovered task", "Private note")
        .unwrap();
    assert!(workspace.link_task(created.id, &kiro).unwrap());
    let task = workspace.task(created.id).unwrap().unwrap();
    let handoff = workspace
        .create_handoff(&pi, &kiro, "Continue after restore")
        .unwrap();
    assert!(workspace.mark_request_seen(&kiro, "event-kiro", 0).unwrap());
    let observations = collector.observations().unwrap();
    let cursor_pi = collector.source_cursor("harness.pi").unwrap();
    let cursor_kiro = collector.source_cursor("harness.kiro").unwrap();
    let links = workspace.task_links(task.id, 10).unwrap();
    let old_snapshot = collector.observation_page(10).unwrap().snapshot_id;

    let bundle = scratch.0.join("bundle");
    let restored = scratch.0.join("restored");
    checked(run([
        "backup",
        "--db",
        path(&db),
        "--bundle",
        path(&bundle),
    ]));

    // The live writer remains usable and unchanged while the snapshot is taken.
    collector.check_history_integrity().unwrap();
    assert_eq!(collector.history_identity().unwrap(), identity);
    assert_eq!(collector.observations().unwrap(), observations);
    assert_no_staging_directories(&scratch.0);

    let output = checked(run([
        "restore",
        "--bundle",
        path(&bundle),
        "--output",
        path(&restored),
    ]));
    let restored_db = restored.join("history.sqlite");
    assert!(output.contains(path(&restored_db)));

    // Reopen the fresh isolated restore read-only before any writable recovery.
    {
        let reader = Store::open_read_only(&restored_db).unwrap();
        reader.check_history_integrity().unwrap();
        assert_eq!(reader.observations().unwrap(), observations);
        assert_eq!(reader.source_cursor("harness.pi").unwrap(), cursor_pi);
        assert_eq!(reader.source_cursor("harness.kiro").unwrap(), cursor_kiro);
        assert_eq!(reader.history_identity().unwrap(), identity);
        let restored_page = reader.observation_page(10).unwrap();
        assert_eq!(restored_page.observations.len(), observations.len());
        assert_ne!(restored_page.snapshot_id, old_snapshot);
        let stale = ObservationQuery {
            snapshot_id: Some(old_snapshot),
            ..ObservationQuery::latest(10)
        };
        assert!(matches!(
            reader.query_observations(&stale),
            Err(StoreError::SnapshotReplaced)
        ));
        let restored_workspace = WorkspaceLedger::open(&restored_db).unwrap();
        assert_eq!(
            restored_workspace
                .list_tasks(10, None)
                .unwrap()
                .items
                .as_slice(),
            std::slice::from_ref(&task)
        );
        assert_eq!(restored_workspace.task_links(task.id, 10).unwrap(), links);
        assert_eq!(
            restored_workspace.list_handoffs(10, None).unwrap().items,
            [handoff]
        );
        let seen = (kiro, "event-kiro".to_owned(), 0);
        assert!(
            restored_workspace
                .seen_requests(std::slice::from_ref(&seen))
                .unwrap()
                .contains(&seen)
        );
    }
    assert_no_staging_directories(&scratch.0);

    let mut restored_writer = Store::open_collector(&restored_db).unwrap();
    assert_eq!(restored_writer.history_identity().unwrap(), identity);
    commit_observation(
        &mut restored_writer,
        "harness.pi",
        Some("cursor-pi"),
        "cursor-pi-2",
        "event-pi-2",
        "session-pi",
        3,
    );
    assert_eq!(
        restored_writer.observations().unwrap().len(),
        observations.len() + 1
    );
    restored_writer.check_history_integrity().unwrap();

    // The original store still accepts writes and keeps the same identity.
    commit_observation(
        &mut collector,
        "harness.kiro",
        Some("cursor-kiro"),
        "cursor-kiro-2",
        "event-kiro-2",
        "session-kiro",
        4,
    );
    collector.check_history_integrity().unwrap();
    assert_eq!(collector.history_identity().unwrap(), identity);
}

#[test]
fn cli_backup_and_restore_failures_leave_live_store_and_files_intact() {
    let scratch = Scratch::new();
    let db = scratch.0.join("live.sqlite");
    let mut collector = Store::open_collector(&db).unwrap();
    let identity = collector.history_identity().unwrap();
    let anchor = commit_observation(
        &mut collector,
        "harness.pi",
        None,
        "cursor-pi",
        "event-pi",
        "session-pi",
        1,
    );
    let task = WorkspaceLedger::open(&db)
        .unwrap()
        .create_task(Some(&anchor), "Live task", "Keep this note")
        .unwrap();
    let observations = collector.observations().unwrap();
    let bundle = scratch.0.join("bundle");
    checked(run([
        "backup",
        "--db",
        path(&db),
        "--bundle",
        path(&bundle),
    ]));
    let archive_history = bundle.join("history.sqlite");
    let archive_workspace = bundle.join("history.sqlite.workspace.sqlite");
    let archive_manifest = bundle.join("agenturm-workspace-backup");
    assert_no_staging_directories(&scratch.0);

    let existing = scratch.0.join("existing.sqlite");
    fs::write(&existing, b"existing").unwrap();
    assert!(
        !run(["backup", "--db", path(&db), "--output", path(&existing)])
            .status
            .success()
    );
    assert_eq!(fs::read(&existing).unwrap(), b"existing");

    let existing_bundle = scratch.0.join("existing-bundle");
    fs::create_dir(&existing_bundle).unwrap();
    fs::write(existing_bundle.join("sentinel"), b"keep").unwrap();
    assert!(
        !run([
            "backup",
            "--db",
            path(&db),
            "--bundle",
            path(&existing_bundle)
        ])
        .status
        .success()
    );
    assert_eq!(fs::read(existing_bundle.join("sentinel")).unwrap(), b"keep");
    assert_no_staging_directories(&scratch.0);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = scratch.0.join("link.sqlite");
        symlink(&db, &link).unwrap();
        assert!(
            !run(["backup", "--db", path(&db), "--output", path(&link)])
                .status
                .success()
        );
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        let link_bundle = scratch.0.join("link-bundle");
        symlink(&existing_bundle, &link_bundle).unwrap();
        assert!(
            !run(["backup", "--db", path(&db), "--bundle", path(&link_bundle)])
                .status
                .success()
        );
        assert!(fs::symlink_metadata(&link_bundle).unwrap().is_symlink());
        assert_eq!(fs::read(existing_bundle.join("sentinel")).unwrap(), b"keep");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let readonly = scratch.0.join("readonly");
        fs::create_dir(&readonly).unwrap();
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o500)).unwrap();
        for args in [
            vec![
                "backup",
                "--db",
                path(&db),
                "--output",
                path(&readonly.join("out.sqlite")),
            ],
            vec![
                "backup",
                "--db",
                path(&db),
                "--bundle",
                path(&readonly.join("out-bundle")),
            ],
            vec![
                "restore",
                "--bundle",
                path(&bundle),
                "--output",
                path(&readonly.join("restored")),
            ],
        ] {
            assert!(!run_args(&args).status.success());
        }
        assert!(!readonly.join("out.sqlite").exists());
        assert!(!readonly.join("out-bundle").exists());
        assert!(!readonly.join("restored").exists());
        assert_no_staging_directories(&readonly);
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o700)).unwrap();
    }

    let truncated_bundle = scratch.0.join("truncated-bundle");
    copy_bundle(&bundle, &truncated_bundle);
    fs::OpenOptions::new()
        .write(true)
        .open(truncated_bundle.join("history.sqlite"))
        .unwrap()
        .set_len(100)
        .unwrap();
    let truncated_restore = scratch.0.join("truncated-restore");
    assert!(
        !run([
            "restore",
            "--bundle",
            path(&truncated_bundle),
            "--output",
            path(&truncated_restore)
        ])
        .status
        .success()
    );
    assert!(!truncated_restore.exists());
    assert_no_staging_directories(&scratch.0);

    let corrupt_sidecar = scratch.0.join("corrupt-sidecar");
    copy_bundle(&bundle, &corrupt_sidecar);
    fs::write(
        corrupt_sidecar.join("history.sqlite.workspace.sqlite"),
        b"not a SQLite database",
    )
    .unwrap();
    let corrupt_restore = scratch.0.join("corrupt-restore");
    assert!(
        !run([
            "restore",
            "--bundle",
            path(&corrupt_sidecar),
            "--output",
            path(&corrupt_restore)
        ])
        .status
        .success()
    );
    assert!(!corrupt_restore.exists());
    assert_no_staging_directories(&scratch.0);

    let corrupt_manifest = scratch.0.join("corrupt-manifest");
    copy_bundle(&bundle, &corrupt_manifest);
    fs::write(corrupt_manifest.join("agenturm-workspace-backup"), b"bad").unwrap();
    let manifest_restore = scratch.0.join("manifest-restore");
    assert!(
        !run([
            "restore",
            "--bundle",
            path(&corrupt_manifest),
            "--output",
            path(&manifest_restore)
        ])
        .status
        .success()
    );
    assert!(!manifest_restore.exists());
    assert_no_staging_directories(&scratch.0);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let symlinked = scratch.0.join("symlinked-bundle");
        copy_bundle(&bundle, &symlinked);
        fs::remove_file(symlinked.join("history.sqlite")).unwrap();
        symlink(&archive_history, symlinked.join("history.sqlite")).unwrap();
        let symlink_restore = scratch.0.join("symlink-restore");
        assert!(
            !run([
                "restore",
                "--bundle",
                path(&symlinked),
                "--output",
                path(&symlink_restore)
            ])
            .status
            .success()
        );
        assert!(!symlink_restore.exists());
    }
    assert!(archive_workspace.is_file());
    assert!(archive_manifest.is_file());
    assert_no_staging_directories(&scratch.0);

    let existing_restore = scratch.0.join("existing-restore");
    fs::create_dir(&existing_restore).unwrap();
    fs::write(existing_restore.join("sentinel"), b"keep").unwrap();
    assert!(
        !run([
            "restore",
            "--bundle",
            path(&bundle),
            "--output",
            path(&existing_restore)
        ])
        .status
        .success()
    );
    assert_eq!(
        fs::read(existing_restore.join("sentinel")).unwrap(),
        b"keep"
    );

    collector.check_history_integrity().unwrap();
    assert_eq!(collector.history_identity().unwrap(), identity);
    assert_eq!(collector.observations().unwrap(), observations);
    assert_eq!(
        WorkspaceLedger::open(&db)
            .unwrap()
            .list_tasks(10, None)
            .unwrap()
            .items,
        [task]
    );
    commit_observation(
        &mut collector,
        "harness.pi",
        Some("cursor-pi"),
        "cursor-pi-2",
        "event-pi-2",
        "session-pi",
        2,
    );
    collector.check_history_integrity().unwrap();
    assert_no_staging_directories(&scratch.0);
}

fn create_compact_cli_store(db: &Path) -> (CompactStore, ContentGrantScope, CompactContentGrant) {
    let mut store = CompactStore::create_fresh_v4(db).unwrap();
    let scope = ContentGrantScope::new(
        ExtensionId::parse("fixture.cli").unwrap(),
        ContentKind::CodexUserText,
        [0x66; 32],
    );
    let grant = store.grant_evidence_content(&scope).unwrap();
    let batch = ObservationBatch::new_deterministic(
        "fixture.cli",
        None,
        "cursor-cli-1",
        vec![StoredObservation {
            event_id: "event-cli-1".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-cli".into()),
                worker_id: Some("worker-cli".into()),
                turn_id: Some("turn-cli-1".into()),
                operation_id: None,
            },
            observed_at_unix_ns: 42,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        }],
    )
    .unwrap();
    assert!(matches!(
        store.admit_batch(&batch).unwrap(),
        AdmissionOutcome::Committed { inserted: 1, .. }
    ));
    (store, scope, grant)
}

fn evidence_owner_for_grant(
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
) -> EvidenceOwner {
    let access_domain = grant
        .binding_fingerprint()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    EvidenceOwner::new(
        scope.source_id().as_str(),
        Some("session-cli".into()),
        access_domain,
    )
    .unwrap()
}

#[test]
fn cli_compact_v4_workspace_bundle_round_trip_preserves_history_and_revokes_grants() {
    let scratch = Scratch::new();
    let db = scratch.0.join("compact.sqlite");
    let (compact, scope, grant) = create_compact_cli_store(&db);
    let before = compact
        .query_observations(&ObservationQuery::latest(10))
        .unwrap();
    drop(compact);

    let bundle = scratch.0.join("compact-bundle");
    checked(run([
        "backup",
        "--compact-v4",
        "--db",
        path(&db),
        "--bundle",
        path(&bundle),
    ]));

    let legacy_bundle = scratch.0.join("legacy-backup-refused");
    let legacy_backup = run([
        "backup",
        "--db",
        path(&db),
        "--bundle",
        path(&legacy_bundle),
    ]);
    assert!(
        !legacy_backup.status.success(),
        "legacy backup must reject a compact-v4 history without opt-in"
    );
    assert!(!legacy_bundle.exists());

    let legacy_refusal_bundle = scratch.0.join("legacy-refusal-bundle");
    copy_bundle(&bundle, &legacy_refusal_bundle);
    let legacy_restored = scratch.0.join("legacy-restore-refused");
    let legacy_restore = run([
        "restore",
        "--bundle",
        path(&legacy_refusal_bundle),
        "--output",
        path(&legacy_restored),
    ]);
    assert!(
        !legacy_restore.status.success(),
        "legacy restore must reject a compact-v4 bundle without opt-in"
    );
    assert!(!legacy_restored.exists());

    let standalone = scratch.0.join("compact-standalone-refused.sqlite");
    let rejected = run([
        "backup",
        "--compact-v4",
        "--db",
        path(&db),
        "--output",
        path(&standalone),
    ]);
    assert_eq!(
        rejected.status.code(),
        Some(2),
        "compact-v4 must reject the standalone database backup form"
    );
    assert!(!standalone.exists());

    let restored = scratch.0.join("compact-restored");
    let output = checked(run([
        "restore",
        "--compact-v4",
        "--bundle",
        path(&bundle),
        "--output",
        path(&restored),
    ]));
    let restored_db = restored.join("history.sqlite");
    assert!(output.contains(path(&restored_db)));

    let restored_store = CompactStore::open_existing(&restored_db).unwrap();
    restored_store.check_integrity().unwrap();
    let after = restored_store
        .query_observations(&ObservationQuery::latest(10))
        .unwrap();
    assert_eq!(after.observations, before.observations);
    assert_ne!(after.snapshot_id, before.snapshot_id);
    let owner = evidence_owner_for_grant(&scope, &grant);
    let sessions = BTreeSet::from(["session-cli".to_owned()]);
    assert!(matches!(
        restored_store.read_evidence_blocks(&scope, &grant, &owner, &sessions, 8, None),
        Err(StoreError::StaleContentGrant)
    ));
    assert_no_staging_directories(&scratch.0);
}

#[test]
fn cli_compact_v4_opt_in_rejects_legacy_history_and_bundle() {
    let scratch = Scratch::new();
    let db = scratch.0.join("legacy.sqlite");
    let mut store = Store::open_collector(&db).unwrap();
    commit_observation(
        &mut store,
        "harness.pi",
        None,
        "cursor-legacy-1",
        "event-legacy-1",
        "session-legacy",
        1,
    );
    drop(store);

    let legacy_bundle = scratch.0.join("legacy-bundle");
    checked(run([
        "backup",
        "--db",
        path(&db),
        "--bundle",
        path(&legacy_bundle),
    ]));

    let compact_backup = scratch.0.join("compact-backup-refused");
    let backup = run([
        "backup",
        "--compact-v4",
        "--db",
        path(&db),
        "--bundle",
        path(&compact_backup),
    ]);
    assert!(!backup.status.success());
    assert!(!compact_backup.exists());

    let compact_restore = scratch.0.join("compact-restore-refused");
    let restore = run([
        "restore",
        "--compact-v4",
        "--bundle",
        path(&legacy_bundle),
        "--output",
        path(&compact_restore),
    ]);
    assert!(!restore.status.success());
    assert!(!compact_restore.exists());
    assert_no_staging_directories(&scratch.0);
}

#[test]
fn cli_compact_v4_restore_rejects_corrupt_or_missing_archive_evidence() {
    let scratch = Scratch::new();
    let db = scratch.0.join("compact.sqlite");
    let (compact, _, _) = create_compact_cli_store(&db);
    drop(compact);
    let bundle = scratch.0.join("compact-bundle");
    checked(run([
        "backup",
        "--compact-v4",
        "--db",
        path(&db),
        "--bundle",
        path(&bundle),
    ]));

    let missing_bundle = scratch.0.join("missing-history-bundle");
    copy_bundle(&bundle, &missing_bundle);
    fs::remove_file(missing_bundle.join("history.sqlite")).unwrap();
    let missing_restore = scratch.0.join("missing-restore");
    let missing = run([
        "restore",
        "--compact-v4",
        "--bundle",
        path(&missing_bundle),
        "--output",
        path(&missing_restore),
    ]);
    assert!(!missing.status.success());
    assert!(!missing_restore.exists());

    let corrupt_bundle = scratch.0.join("corrupt-history-bundle");
    copy_bundle(&bundle, &corrupt_bundle);
    fs::write(
        corrupt_bundle.join("history.sqlite"),
        b"not a sqlite database",
    )
    .unwrap();
    let corrupt_restore = scratch.0.join("corrupt-restore");
    let corrupt = run([
        "restore",
        "--compact-v4",
        "--bundle",
        path(&corrupt_bundle),
        "--output",
        path(&corrupt_restore),
    ]);
    assert!(!corrupt.status.success());
    assert!(!corrupt_restore.exists());

    let corrupt_manifest_bundle = scratch.0.join("corrupt-manifest-bundle");
    copy_bundle(&bundle, &corrupt_manifest_bundle);
    fs::write(
        corrupt_manifest_bundle.join("agenturm-workspace-backup"),
        b"bad",
    )
    .unwrap();
    let manifest_restore = scratch.0.join("manifest-restore");
    let manifest = run([
        "restore",
        "--compact-v4",
        "--bundle",
        path(&corrupt_manifest_bundle),
        "--output",
        path(&manifest_restore),
    ]);
    assert!(!manifest.status.success());
    assert!(!manifest_restore.exists());
    assert_no_staging_directories(&scratch.0);
}

fn commit_observation(
    store: &mut Store,
    source: &str,
    expected: Option<&str>,
    next: &str,
    event_id: &str,
    session: &str,
    observed_at_unix_ns: u64,
) -> WorkspaceAnchor {
    let batch = ObservationBatch::new_deterministic(
        source,
        expected.map(str::to_owned),
        next,
        vec![StoredObservation {
            event_id: event_id.into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(session.into()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns,
            kind: ObservationKind::SessionStarted,
        }],
    )
    .unwrap();
    assert_eq!(
        store.commit_batch(&batch).unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );
    WorkspaceAnchor {
        harness_id: ExtensionId::parse(source).unwrap(),
        session_id: session.into(),
        worker_id: None,
        turn_id: None,
    }
}

fn assert_no_staging_directories(parent: &Path) {
    let leftovers: Vec<_> = fs::read_dir(parent)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().starts_with(".agenturm-backup-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "staging directories remain: {leftovers:?}"
    );
}

fn copy_bundle(source: &Path, destination: &Path) {
    fs::create_dir(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
    }
}

fn run<const N: usize>(args: [&str; N]) -> Output {
    run_args(&args)
}

fn run_args(args: &[&str]) -> Output {
    let binary = std::env::var_os("AGENTURM_TEST_WORKSPACE_BACKUP_BIN")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_agenturm").into());
    Command::new(binary).args(args).output().unwrap()
}

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn path(value: &Path) -> &str {
    value.to_str().unwrap()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agenturm-workspace-backup-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        // Resolve macOS /var -> /private/var once so path assertions match
        // the canonical paths used by the backup and restore library.
        Self(fs::canonicalize(&path).unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
