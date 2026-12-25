use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
    ObservationScope, ObservationStore,
};
use agenturm_store::cleanup_preview::{
    CLEANUP_PREVIEW_MAX_RECORDS, CLEANUP_PREVIEW_SCHEMA, CleanupPreviewStatus, ProtectionState,
    inspect_cleanup_preview_at,
};
use agenturm_store::storage_profile::{
    STORAGE_PROFILE_METADATA_KEY, StorageProfile, StorageProfileKind,
};
use agenturm_store::storage_status::ProfileState;
use agenturm_store::{Store, WorkspaceAnchor, WorkspaceLedger};
use rusqlite::params;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const DAY_NS: u64 = 86_400 * 1_000_000_000;

#[test]
fn saved_cleanup_requires_fresh_confirmation_and_preserves_protected_history() {
    let scratch = Scratch::new("manual");
    let db = scratch.root.join("manual.sqlite");
    let rows = [
        observation("old-private-event", "old", 1),
        observation("protected-event", "saved", 1),
        observation("recent-event", "recent", i64::MAX as u64),
    ];
    {
        let mut store = Store::open(&db).unwrap();
        store
            .commit("harness.fixture", None, "cursor", &rows)
            .unwrap();
        store
            .save_storage_preferences(&StorageProfile::balanced())
            .unwrap();
    }
    let preview = || {
        run_cleanup(
            &scratch,
            &["--dry-run", "--use-saved", "--db", path(&db), "--json"],
        )
    };
    let apply = |token: &str| {
        run_cleanup(
            &scratch,
            &[
                "--apply",
                "--use-saved",
                "--preview",
                token,
                "--db",
                path(&db),
                "--json",
            ],
        )
    };
    let init = || run_cleanup(&scratch, &["--init-protection", "--db", path(&db)]);
    assert!(!preview().status.success());
    assert!(!sidecar(&db, ".workspace.sqlite").exists());
    let enrolled = init();
    assert!(
        enrolled.status.success(),
        "{}",
        String::from_utf8_lossy(&enrolled.stderr)
    );
    let before = directory_snapshot(&scratch.root);
    let first = json(&preview());
    assert_eq!(directory_snapshot(&scratch.root), before);
    assert_eq!(first["eligible"], 2);
    assert_eq!(first["eligible_by_category"]["operations"], 2);
    assert!(!first.to_string().contains("old-private-event"));
    let token = first["preview"].as_str().unwrap();
    assert!(
        !run_cleanup(&scratch, &["--apply", "--use-saved", "--db", path(&db)])
            .status
            .success()
    );
    assert!(
        !run_cleanup(
            &scratch,
            &[
                "--apply",
                "--dry-run",
                "--use-saved",
                "--preview",
                token,
                "--db",
                path(&db)
            ]
        )
        .status
        .success()
    );
    assert!(!apply(&format!("1.{}", "a".repeat(64))).status.success());
    assert_eq!(directory_snapshot(&scratch.root), before);
    let ledger = WorkspaceLedger::open(&db).unwrap();
    ledger
        .create_task(
            Some(&WorkspaceAnchor {
                harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                session_id: "saved".into(),
                worker_id: None,
                turn_id: None,
            }),
            "Synthetic task",
            "",
        )
        .unwrap();
    assert!(!apply(first["preview"].as_str().unwrap()).status.success());
    let second = json(&preview());
    assert_eq!(second["eligible"], 1);
    let token = second["preview"].as_str().unwrap();
    let writer = Store::open(&db).unwrap();
    assert!(!apply(token).status.success());
    drop(writer);
    let side = rusqlite::Connection::open(sidecar(&db, ".workspace.sqlite")).unwrap();
    side.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(!apply(token).status.success());
    side.execute_batch("ROLLBACK").unwrap();
    drop(side);
    // Fail after row deletion but before the visibility barrier commits.
    // Reusing the same preview must work after rollback.
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_barrier BEFORE UPDATE ON agenturm_retention_state
                        BEGIN SELECT RAISE(ABORT, 'synthetic fault'); END;",
    )
    .unwrap();
    assert!(!apply(token).status.success());
    assert_eq!(
        conn.query_row("SELECT count(*) FROM agenturm_observations", [], |row| row
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        3
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM agenturm_retired_observations",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    conn.execute_batch("DROP TRIGGER fail_barrier").unwrap();
    drop(conn);
    let result = apply(token);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(json(&result)["removed"], 1);
    assert!(!apply(token).status.success());
    assert_eq!(json(&preview())["eligible"], 0);
    {
        let mut store = Store::open(&db).unwrap();
        store
            .commit("harness.fixture", None, "cursor", &rows)
            .unwrap();
        let page = store
            .query_observations(&ObservationQuery::latest(10))
            .unwrap();
        assert_eq!(page.observations.len(), 2);
        assert!(
            page.observations
                .iter()
                .all(|row| row.event_id != "old-private-event")
        );
        assert!(store.retention_maintenance_status().unwrap().is_none());
    }
    fs::remove_file(sidecar(&db, ".workspace.sqlite")).unwrap();
    assert!(!init().status.success());
    assert!(!preview().status.success());
}

#[test]
fn saved_cleanup_resumes_bounded_batches_across_restarts() {
    let scratch = Scratch::new("manual-batch");
    let db = scratch.root.join("history.sqlite");
    {
        let mut store = Store::open(&db).unwrap();
        let rows: Vec<_> = (0..501)
            .map(|i| observation(&format!("old-{i}"), "old", 1))
            .collect();
        store
            .commit("harness.fixture", None, "cursor", &rows)
            .unwrap();
        store
            .save_storage_preferences(&StorageProfile::lightweight())
            .unwrap();
    }
    run_cleanup_ok(&scratch, &["--init-protection", "--db", path(&db)]);
    for expected in [500, 1, 0] {
        let report = json(&run_cleanup_ok(
            &scratch,
            &["--dry-run", "--use-saved", "--db", path(&db), "--json"],
        ));
        assert_eq!(report["eligible"], expected);
        let result = json(&run_cleanup_ok(
            &scratch,
            &[
                "--apply",
                "--use-saved",
                "--preview",
                report["preview"].as_str().unwrap(),
                "--db",
                path(&db),
                "--json",
            ],
        ));
        assert_eq!(result["removed"], expected);
        assert_eq!(result["more_possible"], expected == 500);
    }
}

#[test]
fn v2_b04_boundary() {
    let scratch = Scratch::new("boundary");
    let db = scratch.root.join("boundary.sqlite");
    let eval = 10 * DAY_NS;
    let cutoff = eval - 7 * DAY_NS;
    {
        let mut store = Store::open(&db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-boundary",
                &[
                    observation("before-cutoff", "ops", cutoff - 1),
                    observation("at-cutoff", "ops", cutoff),
                    observation("after-cutoff", "ops", cutoff + 1),
                ],
            )
            .unwrap();
    }
    set_profile(&db, StorageProfile::balanced().to_json().unwrap());
    install_empty_pin_schema(&db);

    let caller_before = directory_snapshot(&scratch.root);
    let report = inspect_cleanup_preview_at(&db, eval);
    assert_eq!(report.schema, CLEANUP_PREVIEW_SCHEMA);
    assert_eq!(report.status, CleanupPreviewStatus::Ok);
    assert!(report.dry_run && report.read_only);
    assert_eq!(report.evaluated_at_unix_ns, Some(eval));
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    let operations = &report.categories["operations"];
    assert!(operations.policy_applies);
    assert_eq!(operations.age_limit_ns, Some(7 * DAY_NS));
    assert_eq!(operations.cutoff_unix_ns, Some(cutoff));
    assert_eq!(operations.scanned_records, 3);
    assert_eq!(
        operations.eligible_records, 1,
        "strictly older than cutoff is eligible"
    );
    assert_eq!(
        operations.retained_records, 2,
        "a record exactly at cutoff survives"
    );
    assert_eq!(operations.protected_records, 0);
    assert_eq!(operations.unknown_protection_records, 0);
    assert!(!operations.partial);
    assert!(operations.eligible_row_bytes_estimate > 0);

    assert_eq!(report.logical_estimate.scanned_records, 3);
    assert_eq!(report.logical_estimate.eligible_records, 1);
    assert_eq!(report.logical_estimate.retained_records, 2);
    assert!(!report.logical_estimate.partial);
    assert_eq!(report.policy.profile_state, ProfileState::ProfileSelected);
    assert_eq!(report.policy.profile, Some(StorageProfileKind::Balanced));
    assert_eq!(report.policy.managed, Some(true));
    assert_eq!(
        report.policy.limits["operations"].age_limit_ns,
        Some(7 * DAY_NS)
    );
    assert_eq!(
        report.policy.limits["operations"].cutoff_unix_ns,
        Some(cutoff)
    );
    assert!(report.policy.limits["operations"].policy_applies);

    let output = run_cleanup(&scratch, &["--dry-run", "--db", path(&db), "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cli = json(&output);
    assert_eq!(cli["schema"], CLEANUP_PREVIEW_SCHEMA);
    assert_eq!(cli["status"], "ok");
    assert_eq!(cli["dry_run"], true);
    assert_eq!(cli["read_only"], true);
    assert_eq!(cli["policy"]["profile"], "balanced");
    assert_eq!(
        cli["policy"]["limits"]["operations"]["age_limit_ns"],
        7 * DAY_NS
    );
    assert!(cli["physical_savings_bytes"].is_null());

    // Cleanup without --dry-run is refused and creates nothing.
    let refused = run_cleanup(&scratch, &["--db", path(&db)]);
    assert_ne!(refused.status.code(), Some(0));
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    // Negative control: legacy unlimited profile has no age policy, so the
    // same old record is retained rather than eligible.
    let legacy_db = scratch.root.join("legacy.sqlite");
    {
        let mut store = Store::open(&legacy_db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-legacy",
                &[observation("legacy-old", "ops", 1)],
            )
            .unwrap();
    }
    install_empty_pin_schema(&legacy_db);
    let legacy = inspect_cleanup_preview_at(&legacy_db, eval);
    assert_eq!(legacy.status, CleanupPreviewStatus::Ok);
    assert_eq!(legacy.policy.profile_state, ProfileState::LegacyUnmanaged);
    assert_eq!(legacy.policy.profile, None);
    assert!(!legacy.policy.limits["operations"].policy_applies);
    assert_eq!(legacy.categories["operations"].eligible_records, 0);
    assert_eq!(legacy.categories["operations"].retained_records, 1);
    assert_eq!(legacy.logical_estimate.eligible_records, 0);
}

#[test]
fn v2_f01_missing_workspace_sidecar_is_unknown_in_preview() {
    let scratch = Scratch::new("missing-workspace-sidecar");
    let db = scratch.root.join("history.sqlite");
    let eval = 10 * DAY_NS;
    {
        let mut store = Store::open(&db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-missing-workspace",
                &[observation("old-without-workspace", "ops", 1)],
            )
            .unwrap();
    }
    set_profile(&db, StorageProfile::balanced().to_json().unwrap());
    let workspace_sidecar = sidecar(&db, ".workspace.sqlite");
    assert!(!workspace_sidecar.exists());
    let caller_before = directory_snapshot(&scratch.root);

    let report = inspect_cleanup_preview_at(&db, eval);
    assert_eq!(report.status, CleanupPreviewStatus::Ok);
    assert_eq!(
        report.protection.pinned_evidence.state,
        ProtectionState::Unknown
    );
    assert!(!report.protection.pinned_evidence.verified);
    assert!(!report.protection.pinned_evidence.eligible);
    assert!(!report.protection.complete);
    assert!(!report.protection.record_protection_verified);
    assert_eq!(report.categories["operations"].eligible_records, 0);
    assert_eq!(
        report.categories["operations"].unknown_protection_records,
        1
    );
    assert!(
        !workspace_sidecar.exists(),
        "preview must not create protection state"
    );
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);
}

#[test]
fn v2_b04_neutral() {
    let scratch = Scratch::new("neutral");
    let db = scratch.root.join("neutral.sqlite");
    let eval = 10 * DAY_NS;
    let cutoff = eval - 7 * DAY_NS;
    {
        let mut store = Store::open(&db).unwrap();
        let neutral = |event: &str| Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: event.into(),
            revision: 0,
            identity: ObservationIdentity::session("neutral-session"),
            observed_at_unix_ns: 0,
            kind: ObservationKind::Activity {
                category: "session_discovered".into(),
            },
        };
        let mut cursor: Option<String> = None;
        for event in ["neutral-before", "neutral-at", "neutral-after"] {
            store
                .commit(
                    "harness.fixture",
                    cursor.as_deref(),
                    event,
                    &[neutral(event)],
                )
                .unwrap();
            cursor = Some(event.into());
            let admitted = match event {
                "neutral-before" => cutoff - 1,
                "neutral-at" => cutoff,
                _ => cutoff + 1,
            };
            set_admitted_at(&db, event, admitted);
        }
        // Non-neutral unknown-time rows are not aged by admission time.
        store
            .commit(
                "harness.fixture",
                Some("neutral-after"),
                "cursor-regular",
                &[Observation {
                    harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                    event_id: "regular-zero".into(),
                    revision: 0,
                    identity: ObservationIdentity::session("neutral-session"),
                    observed_at_unix_ns: 0,
                    kind: ObservationKind::Activity {
                        category: "work".into(),
                    },
                }],
            )
            .unwrap();
        set_admitted_at(&db, "regular-zero", cutoff + 100);
        store
            .commit(
                "harness.fixture",
                Some("cursor-regular"),
                "cursor-revision",
                &[Observation {
                    harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                    event_id: "neutral-revision".into(),
                    revision: 1,
                    identity: ObservationIdentity::session("neutral-session"),
                    observed_at_unix_ns: 0,
                    kind: ObservationKind::Activity {
                        category: "session_discovered".into(),
                    },
                }],
            )
            .unwrap();
        set_admitted_at(&db, "neutral-revision", cutoff + 100);
        // A turn-scoped session_discovered row is not the neutral discovery.
        store
            .commit(
                "harness.fixture",
                Some("cursor-revision"),
                "cursor-turn",
                &[Observation {
                    harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                    event_id: "neutral-turn".into(),
                    revision: 0,
                    identity: ObservationIdentity {
                        scope: ObservationScope::Session,
                        session_id: Some("neutral-session".into()),
                        worker_id: None,
                        turn_id: Some("turn-1".into()),
                        operation_id: None,
                    },
                    observed_at_unix_ns: 0,
                    kind: ObservationKind::Activity {
                        category: "session_discovered".into(),
                    },
                }],
            )
            .unwrap();
        set_admitted_at(&db, "neutral-turn", cutoff + 100);
    }
    set_profile(&db, StorageProfile::balanced().to_json().unwrap());
    install_empty_pin_schema(&db);

    let report = inspect_cleanup_preview_at(&db, eval);
    assert_eq!(report.status, CleanupPreviewStatus::Ok);
    let operations = &report.categories["operations"];
    assert_eq!(operations.cutoff_unix_ns, Some(cutoff));
    assert_eq!(operations.scanned_records, 6);
    assert_eq!(
        operations.eligible_records, 4,
        "neutral admitted before cutoff, regular zero-time, revision one and turn-scoped zero-time rows are eligible"
    );
    assert_eq!(
        operations.retained_records, 2,
        "neutral session_discovered admitted at or after cutoff survives"
    );
    assert_eq!(operations.protected_records, 0);
    assert_eq!(operations.unknown_protection_records, 0);
    assert_eq!(report.logical_estimate.eligible_records, 4);
    assert_eq!(report.logical_estimate.retained_records, 2);
}

#[test]
fn v2_b04_protected() {
    let scratch = Scratch::new("protected");
    let db = scratch.root.join("protected.sqlite");
    let eval = 10 * DAY_NS;
    let cutoff = eval - 7 * DAY_NS;
    {
        let mut store = Store::open(&db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-protected",
                &[
                    observation("eligible-old", "eligible-session", cutoff - 2),
                    observation("task-old", "task-session", cutoff - 2),
                    observation("pending-old", "pending-session", cutoff - 2),
                    observation("recent", "recent-session", cutoff + 2),
                ],
            )
            .unwrap();
    }
    set_profile(&db, StorageProfile::balanced().to_json().unwrap());
    let task = WorkspaceLedger::open(&db)
        .unwrap()
        .create_task(
            Some(&WorkspaceAnchor {
                harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                session_id: "task-session".into(),
                worker_id: None,
                turn_id: None,
            }),
            "Synthetic pinned task",
            "Synthetic pinned note",
        )
        .unwrap();
    assert_eq!(task.id, 1);
    install_empty_pin_schema(&db);
    insert_pending_request(&db, "harness.fixture", "pending-session", "pending-event");

    let report = inspect_cleanup_preview_at(&db, eval);
    assert_eq!(report.status, CleanupPreviewStatus::Ok);
    let operations = &report.categories["operations"];
    assert_eq!(operations.scanned_records, 4);
    assert_eq!(operations.eligible_records, 1);
    assert_eq!(operations.protected_records, 2);
    assert_eq!(operations.unknown_protection_records, 0);
    assert_eq!(operations.retained_records, 1);
    assert_eq!(report.logical_estimate.eligible_records, 1);
    assert_eq!(report.logical_estimate.protected_records, 2);

    assert_eq!(
        report.protection.saved_tasks.state,
        ProtectionState::VerifiedPresent
    );
    assert!(report.protection.saved_tasks.verified);
    assert!(report.protection.saved_tasks.eligible);
    assert_eq!(report.protection.saved_tasks.observed_objects, Some(1));
    assert_eq!(report.protection.saved_tasks.matched_records, 1);
    assert_eq!(
        report.protection.unresolved.state,
        ProtectionState::VerifiedPresent
    );
    assert!(report.protection.unresolved.verified);
    assert_eq!(report.protection.unresolved.observed_objects, Some(1));
    assert_eq!(report.protection.unresolved.matched_records, 1);
    assert_eq!(
        report.protection.pinned_evidence.state,
        ProtectionState::VerifiedClear
    );
    assert!(report.protection.pinned_evidence.verified);
    assert!(report.protection.pinned_evidence.eligible);
    assert_eq!(report.protection.pinned_evidence.observed_objects, Some(0));
    assert!(report.protection.complete);
    assert!(report.protection.record_protection_verified);
    assert!(report.coverage.protection_complete);
    assert!(!report.policy.limits["saved_tasks"].policy_applies);
    assert!(!report.policy.limits["pinned_evidence"].policy_applies);
    assert_eq!(report.categories["saved_tasks"].eligible_records, 0);
    assert_eq!(report.categories["pinned_evidence"].eligible_records, 0);

    // Negative control: unreadable saved-task protection marks records unknown
    // and ineligible rather than assuming they are unprotected.
    let corrupt_db = scratch.root.join("corrupt-tasks.sqlite");
    {
        let mut store = Store::open(&corrupt_db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-corrupt",
                &[observation("old-corrupt", "corrupt-session", cutoff - 2)],
            )
            .unwrap();
    }
    set_profile(&corrupt_db, StorageProfile::balanced().to_json().unwrap());
    fs::write(
        sidecar(&corrupt_db, ".workspace.sqlite"),
        b"not a sqlite ledger",
    )
    .unwrap();
    let corrupt = inspect_cleanup_preview_at(&corrupt_db, eval);
    assert_eq!(corrupt.status, CleanupPreviewStatus::Ok);
    assert_eq!(
        corrupt.protection.saved_tasks.state,
        ProtectionState::Unknown
    );
    assert!(!corrupt.protection.saved_tasks.verified);
    assert!(!corrupt.protection.saved_tasks.eligible);
    assert!(!corrupt.protection.record_protection_verified);
    assert_eq!(corrupt.categories["operations"].eligible_records, 0);
    assert_eq!(
        corrupt.categories["operations"].unknown_protection_records,
        1
    );
    assert_eq!(corrupt.logical_estimate.eligible_records, 0);
    assert_eq!(corrupt.logical_estimate.unknown_protection_records, 1);

    // Negative control: an unready pending-request index also makes unresolved
    // protection unverifiable and all candidate records ineligible.
    let unready_db = scratch.root.join("unready-pending.sqlite");
    {
        let mut store = Store::open(&unready_db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-unready",
                &[observation("old-unready", "unready-session", cutoff - 2)],
            )
            .unwrap();
    }
    set_profile(&unready_db, StorageProfile::balanced().to_json().unwrap());
    {
        let connection = rusqlite::Connection::open(&unready_db).unwrap();
        connection
            .execute(
                "UPDATE agenturm_request_index_state SET ready = 0 WHERE singleton = 1",
                [],
            )
            .unwrap();
    }
    let unready = inspect_cleanup_preview_at(&unready_db, eval);
    assert_eq!(unready.status, CleanupPreviewStatus::Ok);
    assert_eq!(
        unready.protection.unresolved.state,
        ProtectionState::Unknown
    );
    assert!(!unready.protection.unresolved.verified);
    assert!(!unready.protection.unresolved.eligible);
    assert!(!unready.protection.record_protection_verified);
    assert_eq!(unready.categories["operations"].eligible_records, 0);
    assert_eq!(
        unready.categories["operations"].unknown_protection_records,
        1
    );
}

#[test]
fn v2_b04_readonly() {
    let scratch = Scratch::new("readonly");
    let db = scratch.root.join("history.sqlite");
    create_schema_for_profile(&db);
    set_profile(&db, StorageProfile::balanced().to_json().unwrap());
    let mut writer = Store::open_collector(&db).unwrap();
    writer
        .commit(
            "harness.fixture",
            None,
            "cursor-before",
            &[
                observation("old-a", "session-a", 1),
                observation("old-b", "session-b", 2),
            ],
        )
        .unwrap();
    let wal = sidecar(&db, "-wal");
    let shm = sidecar(&db, "-shm");
    assert!(wal.is_file(), "fixture must have an active WAL");
    assert!(shm.is_file(), "active WAL must have shared memory");
    let page_before = writer
        .query_observations(&ObservationQuery::latest(100))
        .unwrap();
    let snapshot_before = page_before.snapshot_id;
    let cursor_before = writer.source_cursor("harness.fixture").unwrap();
    let retention_before = writer.automatic_retention_status().unwrap();
    let writer_lock = scratch.root.join(".history.sqlite.agenturm-writer.lock");
    assert!(writer_lock.is_file(), "fixture writer owns its lock");
    let caller_before = directory_snapshot(&scratch.root);

    for _ in 0..2 {
        let output = run_cleanup(&scratch, &["--dry-run", "--db", path(&db), "--json"]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report = json(&output);
        assert_eq!(report["status"], "ok");
        assert_eq!(
            report["snapshot"]["history_snapshot_id"],
            serde_json::to_value(snapshot_before).unwrap()
        );
        assert_eq!(
            report["snapshot"]["existing_retention_cutoff_unix_ns"],
            retention_before.cutoff_unix_ns
        );
        assert_eq!(directory_snapshot(&scratch.root), caller_before);
        assert_eq!(
            writer.source_cursor("harness.fixture").unwrap(),
            cursor_before
        );
        assert_eq!(
            writer
                .query_observations(&ObservationQuery::latest(100))
                .unwrap()
                .snapshot_id,
            snapshot_before
        );
        assert_eq!(
            writer.automatic_retention_status().unwrap(),
            retention_before
        );
        assert_eq!(directory_snapshot(&scratch.root), caller_before);
        assert_temp_clean(&scratch);
    }

    // Pinned evaluation time makes repeated previews byte-for-byte equal while
    // leaving caller files, cursor, snapshot, cutoff and data untouched.
    let fixed = inspect_cleanup_preview_at(&db, 10 * DAY_NS);
    let repeated = inspect_cleanup_preview_at(&db, 10 * DAY_NS);
    assert_eq!(fixed, repeated);
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);
    assert_eq!(fixed.logical_estimate.scanned_records, 2);
    assert_eq!(fixed.snapshot.existing_retention_cutoff_unix_ns, Some(0));
    assert_eq!(fixed.snapshot.history_snapshot_id, Some(snapshot_before));

    // Positive control: the writer remains usable after previews and its
    // cursor/observations continue normally.
    writer
        .commit(
            "harness.fixture",
            Some("cursor-before"),
            "cursor-after",
            &[observation("after", "session-a", 3)],
        )
        .unwrap();
    assert_eq!(
        writer.source_cursor("harness.fixture").unwrap().as_deref(),
        Some("cursor-after")
    );
    assert_eq!(
        writer
            .query_observations(&ObservationQuery::latest(100))
            .unwrap()
            .observations
            .len(),
        3
    );
    drop(writer);

    // Read-only directory with a WAL-only copy: no SHM, lock or other caller
    // sidecar may be created, and repeated runs leave mode and bytes intact.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let caller = scratch.root.join("readonly-caller");
        let ro_db = caller.join("history.sqlite");
        create_wal_only_fixture(&scratch, &caller, &ro_db);
        let ro_wal = sidecar(&ro_db, "-wal");
        assert!(!sidecar(&ro_db, "-shm").exists());
        assert_eq!(
            entries(&caller),
            vec!["history.sqlite".to_owned(), "history.sqlite-wal".to_owned()]
        );
        let mut restore = RestorePermissions::default();
        restore.record(&ro_db);
        restore.record(&ro_wal);
        restore.record(&caller);
        fs::set_permissions(&ro_db, fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(&ro_wal, fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(&caller, fs::Permissions::from_mode(0o555)).unwrap();
        let ro_before = directory_snapshot(&caller);
        let first = json(&run_cleanup_ok(
            &scratch,
            &["--dry-run", "--db", path(&ro_db), "--json"],
        ));
        assert_eq!(first["status"], "ok");
        assert_eq!(first["policy"]["profile"], "balanced");
        assert!(!sidecar(&ro_db, "-shm").exists());
        assert_eq!(entry_mode(&fs::metadata(&caller).unwrap()), 0o555);
        assert_eq!(directory_snapshot(&caller), ro_before);
        assert_temp_clean(&scratch);
        let second = json(&run_cleanup_ok(
            &scratch,
            &["--dry-run", "--db", path(&ro_db), "--json"],
        ));
        assert_eq!(
            second["snapshot"]["history_snapshot_id"],
            first["snapshot"]["history_snapshot_id"]
        );
        assert_eq!(second["logical_estimate"], first["logical_estimate"]);
        assert!(!sidecar(&ro_db, "-shm").exists());
        assert_eq!(entry_mode(&fs::metadata(&caller).unwrap()), 0o555);
        assert_eq!(directory_snapshot(&caller), ro_before);
        assert_temp_clean(&scratch);
        drop(restore);
    }
}

#[test]
fn v2_b04_estimate() {
    let scratch = Scratch::new("estimate");
    let db = scratch.root.join("estimate.sqlite");
    let eval = 10 * DAY_NS;
    let rows = (0..600)
        .map(|index| observation(&format!("bulk-{index:04}"), "bulk-session", 1))
        .collect::<Vec<_>>();
    {
        let mut store = Store::open(&db).unwrap();
        store
            .commit("harness.fixture", None, "cursor-bulk", &rows)
            .unwrap();
    }
    set_profile(&db, StorageProfile::balanced().to_json().unwrap());
    install_empty_pin_schema(&db);

    let report = inspect_cleanup_preview_at(&db, eval);
    assert_eq!(report.status, CleanupPreviewStatus::Ok);
    assert_eq!(report.coverage.page_size, 64);
    assert_eq!(report.coverage.max_pages, 8);
    assert_eq!(report.coverage.max_records, 512);
    assert_eq!(report.coverage.pages_scanned, 8);
    assert_eq!(
        report.coverage.records_scanned,
        CLEANUP_PREVIEW_MAX_RECORDS as u64
    );
    assert!(report.coverage.truncated);
    assert!(!report.coverage.scan_complete);
    assert!(report.coverage.counts_partial);
    assert!(!report.coverage.complete);
    assert!(report.coverage.reason.is_some());
    assert_eq!(
        report.logical_estimate.scanned_records,
        CLEANUP_PREVIEW_MAX_RECORDS as u64
    );
    assert_eq!(
        report.logical_estimate.eligible_records,
        CLEANUP_PREVIEW_MAX_RECORDS as u64
    );
    assert!(report.logical_estimate.partial);
    assert!(report.categories["operations"].partial);
    assert!(report.replay_overhead.partial);
    assert_eq!(
        report.replay_overhead.estimated_retired_identity_rows_added,
        report.logical_estimate.eligible_records
    );
    assert!(report.replay_overhead.receipts_retained);
    assert!(report.physical_savings_bytes.is_none());
    assert!(
        report
            .physical_savings_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("unknown") && !reason.contains("exact 0"))
    );
    assert!(report.logical_estimate.eligible_row_bytes_estimate > 0);

    let json_output = run_cleanup_ok(&scratch, &["--dry-run", "--db", path(&db), "--json"]);
    let json_value = json(&json_output);
    assert!(json_value["physical_savings_bytes"].is_null());
    assert!(
        json_value["physical_savings_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("unknown"))
    );
    assert_eq!(json_value["coverage"]["counts_partial"], true);
    assert_eq!(json_value["logical_estimate"]["partial"], true);
    let human = run_cleanup_ok(&scratch, &["--dry-run", "--db", path(&db)]);
    let human_text = String::from_utf8(human.stdout).unwrap();
    assert!(human_text.contains("Dry run"));
    assert!(human_text.contains("Physical savings: unknown"));
    assert!(human_text.contains("partial"));

    // Positive control: a complete small scan still reports unknown physical
    // savings, never zero or an exact reclaimable number.
    let small_db = scratch.root.join("small.sqlite");
    {
        let mut store = Store::open(&small_db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-small",
                &[
                    observation("small-a", "small-session", 1),
                    observation("small-b", "small-session", 2),
                ],
            )
            .unwrap();
    }
    set_profile(&small_db, StorageProfile::balanced().to_json().unwrap());
    install_empty_pin_schema(&small_db);
    let small = inspect_cleanup_preview_at(&small_db, eval);
    assert_eq!(small.status, CleanupPreviewStatus::Ok);
    assert!(small.coverage.scan_complete);
    assert!(!small.coverage.counts_partial);
    assert!(!small.logical_estimate.partial);
    assert_eq!(small.logical_estimate.eligible_records, 2);
    assert!(small.physical_savings_bytes.is_none());
    assert!(small.physical_savings_reason.is_some());
    assert!(small.replay_overhead.receipts_retained);
    assert_eq!(
        small.replay_overhead.estimated_retired_identity_rows_added,
        2
    );
    assert_eq!(small.policy.profile, Some(StorageProfileKind::Balanced));

    // Missing database: no creation, unknown physical savings remains null.
    let missing = scratch.root.join("absent.sqlite");
    let missing_report = inspect_cleanup_preview_at(&missing, eval);
    assert_eq!(missing_report.status, CleanupPreviewStatus::Missing);
    assert!(missing_report.physical_savings_bytes.is_none());
    assert!(missing_report.physical_savings_reason.is_some());
    assert!(!missing.exists());
    let missing_output = run_cleanup(&scratch, &["--dry-run", "--db", path(&missing), "--json"]);
    assert_eq!(missing_output.status.code(), Some(2));
    let missing_json = json(&missing_output);
    assert_eq!(missing_json["status"], "missing");
    assert!(missing_json["physical_savings_bytes"].is_null());
    assert!(!missing.exists());
    assert_temp_clean(&scratch);

    // Default-path cleanup preview is also read-only: it never creates the
    // state/home directories or a history file.
    let default_output = run_cleanup(&scratch, &["--dry-run", "--json"]);
    assert_eq!(default_output.status.code(), Some(2));
    let default_json = json(&default_output);
    assert_eq!(default_json["status"], "missing");
    assert!(default_json["physical_savings_bytes"].is_null());
    assert!(!scratch.home.exists());
    assert!(!scratch.state.exists());
    assert_temp_clean(&scratch);
}

#[test]
fn v2_b04_privacy_and_catalog() {
    const PATH_SENTINEL: &str = "SENTINEL-CLEANUP-PATH-7f31";
    const ID_SENTINEL: &str = "SENTINEL-CLEANUP-ID-9a42";
    const CONTENT_SENTINEL: &str = "SENTINEL-CLEANUP-CONTENT-c8d3";

    let scratch = Scratch::new(&format!("privacy-{PATH_SENTINEL}"));
    let db = scratch.root.join(format!("{PATH_SENTINEL}.sqlite"));
    {
        let mut store = Store::open(&db).unwrap();
        store
            .commit(
                "harness.fixture",
                None,
                "cursor-privacy",
                &[Observation {
                    harness_id: ExtensionId::parse("harness.fixture").unwrap(),
                    event_id: format!("{ID_SENTINEL}-event"),
                    revision: 0,
                    identity: ObservationIdentity::session(format!("{ID_SENTINEL}-session")),
                    observed_at_unix_ns: 1,
                    kind: ObservationKind::Activity {
                        category: CONTENT_SENTINEL.into(),
                    },
                }],
            )
            .unwrap();
    }
    set_profile(&db, StorageProfile::balanced().to_json().unwrap());

    // Positive control: the fixture retains the synthetic private values.
    let mut fixture_has_id = false;
    for candidate in [db.clone(), sidecar(&db, "-wal")] {
        if let Ok(bytes) = fs::read(&candidate)
            && bytes
                .windows(ID_SENTINEL.len())
                .any(|window| window == ID_SENTINEL.as_bytes())
        {
            fixture_has_id = true;
        }
    }
    assert!(
        fixture_has_id,
        "fixture must store the synthetic identifier"
    );

    let catalog_before = catalog_fingerprint(&db);
    let caller_before = directory_snapshot(&scratch.root);
    let output = run_cleanup_ok(&scratch, &["--dry-run", "--db", path(&db), "--json"]);
    let json_text = String::from_utf8(output.stdout).unwrap();
    let stderr_text = String::from_utf8(output.stderr).unwrap();
    let combined = format!("{json_text}{stderr_text}");
    let report: Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(report["schema"], CLEANUP_PREVIEW_SCHEMA);
    assert_eq!(report["status"], "ok");
    for secret in [
        PATH_SENTINEL,
        ID_SENTINEL,
        CONTENT_SENTINEL,
        path(&db),
        path(&scratch.root),
        path(&scratch.home),
        path(&scratch.state),
        path(&scratch.tmp),
    ] {
        assert!(
            !combined.contains(secret),
            "cleanup preview JSON leaked private value {secret:?}"
        );
    }
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_eq!(catalog_fingerprint(&db), catalog_before);
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    let human = run_cleanup_ok(&scratch, &["--dry-run", "--db", path(&db)]);
    let human_text = format!(
        "{}{}",
        String::from_utf8(human.stdout).unwrap(),
        String::from_utf8(human.stderr).unwrap()
    );
    assert!(human_text.contains("cleanup preview"));
    for secret in [
        PATH_SENTINEL,
        ID_SENTINEL,
        CONTENT_SENTINEL,
        path(&db),
        path(&scratch.root),
        path(&scratch.home),
        path(&scratch.state),
        path(&scratch.tmp),
    ] {
        assert!(
            !human_text.contains(secret),
            "cleanup preview human output leaked private value {secret:?}"
        );
    }
    assert_eq!(directory_snapshot(&scratch.root), caller_before);
    assert_eq!(catalog_fingerprint(&db), catalog_before);
    assert_temp_clean(&scratch);
}

struct Scratch {
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
    tmp: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let preferred = PathBuf::from("/tmp/opencode");
        let base = if preferred.is_dir() {
            preferred
        } else {
            std::env::temp_dir()
        };
        let root = base.join(format!(
            "agenturm-storage-cleanup-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(&root).unwrap();
        let home = root.join("home");
        let state = root.join("state");
        let tmp = root.join("tmp");
        fs::create_dir(&tmp).unwrap();
        Self {
            root,
            home,
            state,
            tmp,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_cleanup(scratch: &Scratch, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .arg("storage")
        .arg("cleanup")
        .args(args)
        .env_clear()
        .env("HOME", &scratch.home)
        .env("XDG_STATE_HOME", &scratch.state)
        .env("TMPDIR", &scratch.tmp)
        .env("PATH", "")
        .output()
        .unwrap()
}

fn run_cleanup_ok(scratch: &Scratch, args: &[&str]) -> Output {
    let output = run_cleanup(scratch, args);
    assert!(
        output.status.success(),
        "storage cleanup failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid storage cleanup JSON ({error}): stdout={:?} stderr={:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn observation(event: &str, session: &str, observed_at: u64) -> Observation {
    Observation {
        harness_id: ExtensionId::parse("harness.fixture").unwrap(),
        event_id: event.into(),
        revision: 0,
        identity: ObservationIdentity::session(session),
        observed_at_unix_ns: observed_at,
        kind: ObservationKind::Activity {
            category: "work".into(),
        },
    }
}

fn create_schema_for_profile(db: &Path) {
    drop(Store::open(db).unwrap());
    remove_writer_lock(db);
}

fn set_profile(db: &Path, encoded: String) {
    let connection = rusqlite::Connection::open(db).unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![STORAGE_PROFILE_METADATA_KEY, encoded],
        )
        .unwrap();
}

fn set_admitted_at(db: &Path, event_id: &str, admitted_at: u64) {
    let connection = rusqlite::Connection::open(db).unwrap();
    connection
        .execute(
            "UPDATE agenturm_history_batches SET admitted_at_unix_ns = ?1
             WHERE request_id = (
                 SELECT request_id FROM agenturm_observations WHERE event_id = ?2 LIMIT 1
             )",
            params![admitted_at as i64, event_id],
        )
        .unwrap();
}

fn install_empty_pin_schema(db: &Path) {
    let workspace = WorkspaceLedger::open(db).unwrap();
    let task = workspace
        .create_task(None, "Synthetic fixture initialization", "fixture only")
        .unwrap();
    assert!(workspace.delete_task(task.id).unwrap());
    drop(workspace);
    let store = Store::open(db).unwrap();
    let identity = store.history_identity().unwrap();
    drop(store);
    let connection = rusqlite::Connection::open(sidecar(db, ".workspace.sqlite")).unwrap();
    connection.execute_batch(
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
    ).unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_e07_protection_meta VALUES (1, ?1, 1)",
            [identity],
        )
        .unwrap();
}

fn insert_pending_request(db: &Path, source: &str, session: &str, event: &str) {
    let connection = rusqlite::Connection::open(db).unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_request_index
             (source_id, session_id, event_id, revision, observed_at_unix_ns,
              turn_id, worker_id, kind, reason, request_id, valid_from, valid_until)
             VALUES (?1, ?2, ?3, 0, 1, NULL, NULL, 'approval',
                     'native_approval_request', NULL, 0, NULL)",
            params![source, session, event],
        )
        .unwrap();
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

fn remove_writer_lock(db: &Path) {
    let lock = db.parent().unwrap().join(format!(
        ".{}.agenturm-writer.lock",
        db.file_name().unwrap().to_string_lossy()
    ));
    if lock.exists() {
        fs::remove_file(lock).unwrap();
    }
}

fn entries(root: &Path) -> Vec<String> {
    let mut names = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn assert_temp_clean(scratch: &Scratch) {
    assert_eq!(
        entries(&scratch.tmp),
        Vec::<String>::new(),
        "private snapshot temporary directory was not cleaned up"
    );
}

fn catalog_fingerprint(db: &Path) -> String {
    let connection =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mut digest = Sha256::new();
    for sql in [
        "SELECT source_id, session_id, last_activity_unix_ns, latest_sequence, observation_count
         FROM agenturm_session_summaries ORDER BY source_id, session_id",
        "SELECT singleton, ready, ready_from, legacy_watermark, position, end_position
         FROM agenturm_request_index_state ORDER BY singleton",
        "SELECT singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
         FROM agenturm_retention_state ORDER BY singleton",
        "SELECT source_id, event_id, revision, observed_at_unix_ns
         FROM agenturm_observations ORDER BY source_id, event_id, revision",
    ] {
        let mut statement = connection.prepare(sql).unwrap();
        let columns = statement.column_count();
        let mut rows = statement.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for column in 0..columns {
                let value: rusqlite::types::Value = row.get(column).unwrap();
                digest.update(format!("{value:?}\0"));
            }
            digest.update(b"\n");
        }
        digest.update(b"\xff");
    }
    format!("{:x}", digest.finalize())
}

#[derive(Debug, Eq, PartialEq)]
enum EntryState {
    Dir { mode: u32 },
    File { mode: u32, len: u64, sha256: String },
}

fn directory_snapshot(root: &Path) -> BTreeMap<PathBuf, EntryState> {
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            let mode = entry_mode(&metadata);
            if metadata.is_dir() {
                result.insert(relative, EntryState::Dir { mode });
                pending.push(path);
            } else if metadata.is_file() {
                result.insert(
                    relative,
                    EntryState::File {
                        mode,
                        len: metadata.len(),
                        sha256: sha256_file(&path),
                    },
                );
            } else {
                panic!("unexpected non-regular fixture entry {}", path.display());
            }
        }
    }
    result
}

fn sha256_file(path: &Path) -> String {
    let digest = Sha256::digest(fs::read(path).unwrap());
    format!("{digest:x}")
}

fn entry_mode(metadata: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0
    }
}

fn create_wal_only_fixture(scratch: &Scratch, caller: &Path, db: &Path) {
    let source_dir = scratch.root.join("wal-cleanup-source");
    let _ = fs::remove_dir_all(&source_dir);
    fs::create_dir(&source_dir).unwrap();
    let source_db = source_dir.join("history.sqlite");
    create_schema_for_profile(&source_db);
    set_profile(&source_db, StorageProfile::balanced().to_json().unwrap());
    let mut writer = Store::open_collector(&source_db).unwrap();
    writer
        .commit(
            "harness.fixture",
            None,
            "cursor-wal-only",
            &[
                observation("wal-old-a", "wal-session", 1),
                observation("wal-old-b", "wal-session", 2),
            ],
        )
        .unwrap();
    let source_wal = sidecar(&source_db, "-wal");
    assert!(source_wal.is_file(), "source fixture must have a WAL");
    assert!(sidecar(&source_db, "-shm").is_file());
    fs::create_dir_all(caller).unwrap();
    fs::copy(&source_db, db).unwrap();
    fs::copy(&source_wal, sidecar(db, "-wal")).unwrap();
    drop(writer);
    assert!(!sidecar(db, "-shm").exists());
}

#[cfg(unix)]
#[derive(Default)]
struct RestorePermissions {
    entries: Vec<(PathBuf, u32)>,
}

#[cfg(unix)]
impl RestorePermissions {
    fn record(&mut self, path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        self.entries.push((path.to_path_buf(), mode));
    }
}

#[cfg(unix)]
impl Drop for RestorePermissions {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        for (path, mode) in &self.entries {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(*mode));
        }
    }
}

fn path(value: &Path) -> &str {
    value.to_str().unwrap()
}
