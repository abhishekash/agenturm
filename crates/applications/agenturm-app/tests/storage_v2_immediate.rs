#![cfg(any(target_os = "linux", target_os = "macos"))]

//! B07 qualification of the immediate storage-fix stack on isolated synthetic
//! histories. Every database and synthetic provider fixture lives under a
//! temporary directory owned by the test; no operator state is read or written.

#[allow(dead_code)]
#[path = "support/macos_fixtures.rs"]
mod macos_fixtures;

use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
    ObservationStore,
};
use agenturm_store::cleanup_preview::{
    CLEANUP_PREVIEW_SCHEMA, CleanupPreviewStatus, inspect_cleanup_preview_at,
};
use agenturm_store::physical_compaction::COMPACTION_SCHEMA;
use agenturm_store::storage_profile::{STORAGE_PROFILE_METADATA_KEY, StorageProfile};
use agenturm_store::storage_status::ProfileState;
use agenturm_store::{
    AutomaticRetentionPolicy, RetentionMaintenanceState, Store, WorkspaceAnchor, WorkspaceLedger,
};
use macos_fixtures::FixtureRoot;
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const HOUR_NS: u64 = 60 * 60 * 1_000_000_000;
const DAY_NS: u64 = 24 * HOUR_NS;
const SOURCE: &str = "harness.fixture";

#[test]
fn v2_b07_policy() {
    let fixture = FixtureRoot::build();
    let provider_before = tree_hashes(fixture.root());
    let scratch = Scratch::new("policy");
    let db = scratch.db();
    let now = unix_now_ns();

    {
        let mut store = Store::open_collector(&db).unwrap();
        commit_observations(
            &mut store,
            "cursor-policy-seed",
            &[
                activity("policy-old", "policy-session", now - 60 * DAY_NS),
                activity("policy-recent", "policy-session", now - HOUR_NS),
            ],
        );
        drop(store);
    }
    install_empty_pin_schema(&db);

    let set = json(run_ok(
        &scratch,
        &[
            "retention",
            "set",
            "--max-age-days",
            "30",
            "--db",
            path(&db),
        ],
    ));
    assert_eq!(set["policy"]["max_age_ns"], 30 * DAY_NS);
    assert_eq!(set["cutoff_unix_ns"], 0);

    let config = write_host_config(&scratch);
    for restart in 1..=2 {
        let collected = run_ok(
            &scratch,
            &["collect", "--config", path(&config), "--db", path(&db)],
        );
        assert!(
            String::from_utf8_lossy(&collected.stdout).contains("host.fixture"),
            "managed restart {restart} must run the configured collector"
        );
        let status = json(run_ok(
            &scratch,
            &["retention", "status", "--db", path(&db)],
        ));
        assert_eq!(
            status["policy"]["max_age_ns"],
            30 * DAY_NS,
            "explicit 30-day age must survive managed restart {restart}"
        );
        assert_eq!(status["cutoff_unix_ns"], 0);
        let reader = Store::open_read_only(&db).unwrap();
        assert_eq!(
            reader.automatic_retention_status().unwrap().policy,
            Some(AutomaticRetentionPolicy {
                max_age_ns: Some(30 * DAY_NS),
            })
        );
        let rows = reader
            .query_observations(&ObservationQuery::latest(100))
            .unwrap()
            .observations;
        assert!(rows.iter().any(|row| row.event_id == "policy-old"));
        assert!(rows.iter().any(|row| row.event_id == "policy-recent"));
    }

    // Positive control: the surviving policy is active and removes only the
    // old observation while preserving the cursor and recent row.
    let applied = json(run_ok(&scratch, &["retention", "run", "--db", path(&db)]));
    assert_eq!(applied["outcome"]["removed_observations"], 1);
    let cutoff = applied["status"]["cutoff_unix_ns"].as_u64().unwrap();
    assert!(cutoff > 0);
    {
        let reader = Store::open_read_only(&db).unwrap();
        let rows = reader.observations().unwrap();
        let ids = rows
            .iter()
            .map(|(_, row)| row.event_id.as_str())
            .collect::<Vec<_>>();
        assert!(!ids.contains(&"policy-old"));
        assert!(ids.contains(&"policy-recent"));
        assert_eq!(
            reader.source_cursor(SOURCE).unwrap().as_deref(),
            Some("cursor-policy-seed")
        );
    }

    // Negative control: an invalid age option is refused without changing the
    // surviving policy or history.
    let rejected = run(
        &scratch,
        &["retention", "set", "--max-age-days", "0", "--db", path(&db)],
    );
    assert!(!rejected.status.success());
    let unchanged = json(run_ok(
        &scratch,
        &["retention", "status", "--db", path(&db)],
    ));
    assert_eq!(unchanged["policy"]["max_age_ns"], 30 * DAY_NS);
    assert_eq!(unchanged["cutoff_unix_ns"], cutoff);

    // Explicit disable survives two managed restarts while preserving
    // unrelated old observations and the established cutoff.
    let disabled_db = scratch.root.join("disabled.sqlite");
    {
        let mut store = Store::open_collector(&disabled_db).unwrap();
        commit_observations(
            &mut store,
            "cursor-disable-seed",
            &[
                activity("disable-old", "disable-session", now - 60 * DAY_NS),
                activity("disable-recent", "disable-session", now - HOUR_NS),
            ],
        );
    }
    let set_then_disable = run_ok(
        &scratch,
        &[
            "retention",
            "set",
            "--max-age-days",
            "30",
            "--db",
            path(&disabled_db),
        ],
    );
    assert_eq!(json(&set_then_disable)["policy"]["max_age_ns"], 30 * DAY_NS);
    let disabled = json(run_ok(
        &scratch,
        &["retention", "disable", "--db", path(&disabled_db)],
    ));
    assert!(disabled["policy"]["max_age_ns"].is_null());
    assert_eq!(disabled["cutoff_unix_ns"], 0);

    for restart in 1..=2 {
        let collected = run_ok(
            &scratch,
            &[
                "collect",
                "--config",
                path(&config),
                "--db",
                path(&disabled_db),
            ],
        );
        assert!(collected.status.success());
        let status = json(run_ok(
            &scratch,
            &["retention", "status", "--db", path(&disabled_db)],
        ));
        assert!(
            status["policy"]["max_age_ns"].is_null(),
            "explicit disable must survive managed restart {restart}"
        );
        assert_eq!(status["cutoff_unix_ns"], 0);
        let reader = Store::open_read_only(&disabled_db).unwrap();
        assert_eq!(
            reader.automatic_retention_status().unwrap().policy,
            Some(AutomaticRetentionPolicy { max_age_ns: None })
        );
        assert_eq!(
            reader.automatic_retention_status().unwrap().cutoff_unix_ns,
            0
        );
        let ids = reader
            .observations()
            .unwrap()
            .into_iter()
            .map(|(_, row)| row.event_id)
            .collect::<Vec<_>>();
        assert!(ids.contains(&"disable-old".to_owned()));
        assert!(ids.contains(&"disable-recent".to_owned()));
    }

    let after_disable = json(run_ok(
        &scratch,
        &["retention", "run", "--db", path(&disabled_db)],
    ));
    assert!(after_disable["outcome"].is_null());
    assert_eq!(after_disable["status"]["cutoff_unix_ns"], 0);
    {
        let reader = Store::open_read_only(&disabled_db).unwrap();
        let ids = reader
            .observations()
            .unwrap()
            .into_iter()
            .map(|(_, row)| row.event_id)
            .collect::<Vec<_>>();
        assert!(ids.contains(&"disable-old".to_owned()));
        assert!(ids.contains(&"disable-recent".to_owned()));
        assert_eq!(
            reader.source_cursor(SOURCE).unwrap().as_deref(),
            Some("cursor-disable-seed")
        );
    }
    assert_eq!(tree_hashes(fixture.root()), provider_before);
}

#[test]
fn v2_b07_preview() {
    let fixture = FixtureRoot::build();
    let provider_before = tree_hashes(fixture.root());
    let scratch = Scratch::new("preview");
    let db = scratch.db();
    let eval = unix_now_ns();
    let cutoff = eval - 7 * DAY_NS;

    let old = (0..6)
        .map(|index| {
            activity(
                &format!("preview-old-{index}"),
                "preview-old-session",
                cutoff - (index as u64 + 1) * HOUR_NS,
            )
        })
        .collect::<Vec<_>>();
    let mut rows = old;
    rows.push(activity(
        "preview-boundary",
        "preview-boundary-session",
        cutoff,
    ));
    rows.push(activity(
        "preview-recent-0",
        "preview-recent-session",
        cutoff + HOUR_NS,
    ));
    rows.push(activity(
        "preview-recent-1",
        "preview-recent-session",
        cutoff + 2 * HOUR_NS,
    ));
    rows.push(activity(
        "preview-recent-2",
        "preview-recent-session",
        cutoff + 3 * HOUR_NS,
    ));
    rows.push(activity(
        "preview-saved-task",
        "preview-saved-session",
        cutoff + 4 * HOUR_NS,
    ));
    rows.push(activity(
        "preview-pending",
        "preview-pending-session",
        cutoff + 5 * HOUR_NS,
    ));

    {
        let mut store = Store::open_collector(&db).unwrap();
        commit_observations(&mut store, "cursor-preview", &rows);
    }
    write_profile(&db, &StorageProfile::balanced());
    {
        let mut store = Store::open_collector(&db).unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(7 * DAY_NS),
            })
            .unwrap();
    }
    WorkspaceLedger::open(&db)
        .unwrap()
        .create_task(
            Some(&WorkspaceAnchor {
                harness_id: ExtensionId::parse(SOURCE).unwrap(),
                session_id: "preview-saved-session".into(),
                worker_id: None,
                turn_id: None,
            }),
            "Synthetic preview task",
            "Synthetic preview note",
        )
        .unwrap();
    install_empty_pin_schema(&db);
    insert_pending_request(&db, SOURCE, "preview-pending-session", "preview-pending");
    remove_writer_lock(&db);

    let report = inspect_cleanup_preview_at(&db, eval);
    assert_eq!(report.schema, CLEANUP_PREVIEW_SCHEMA);
    assert_eq!(report.status, CleanupPreviewStatus::Ok);
    assert!(report.dry_run && report.read_only);
    assert_eq!(report.evaluated_at_unix_ns, Some(eval));
    assert_eq!(report.snapshot.existing_retention_cutoff_unix_ns, Some(0));
    assert_eq!(report.policy.profile_state, ProfileState::ProfileSelected);
    assert_eq!(
        report.policy.profile,
        Some(agenturm_store::storage_profile::StorageProfileKind::Balanced)
    );
    let operations = &report.categories["operations"];
    assert!(operations.policy_applies);
    assert_eq!(operations.age_limit_ns, Some(7 * DAY_NS));
    assert_eq!(operations.cutoff_unix_ns, Some(cutoff));
    assert_eq!(operations.scanned_records, 12);
    assert_eq!(operations.eligible_records, 6, "{report:#?}");
    assert_eq!(operations.protected_records, 2);
    assert_eq!(operations.retained_records, 4);
    assert_eq!(report.logical_estimate.scanned_records, 12);
    assert_eq!(report.logical_estimate.eligible_records, 6);
    assert_eq!(report.logical_estimate.protected_records, 2);
    assert_eq!(report.logical_estimate.retained_records, 4);
    assert!(!report.logical_estimate.partial);
    assert_eq!(
        report.replay_overhead.estimated_retired_identity_rows_added,
        report.logical_estimate.eligible_records
    );
    assert!(report.physical_savings_bytes.is_none());
    assert!(report.physical_savings_reason.is_some());
    assert_eq!(report.protection.saved_tasks.matched_records, 1);
    assert_eq!(report.protection.unresolved.matched_records, 1);
    assert!(report.protection.record_protection_verified);

    let caller_before = tree_hashes(&scratch.root);
    let status_output = run_ok(
        &scratch,
        &["storage", "status", "--db", path(&db), "--json"],
    );
    let status = json(&status_output);
    assert_eq!(status["status"], "ok");
    assert_eq!(status["profile"]["state"], "profile_selected");
    assert_eq!(status["profile"]["profile"], "balanced");
    let preview_output = run_ok(
        &scratch,
        &[
            "storage",
            "cleanup",
            "--dry-run",
            "--db",
            path(&db),
            "--json",
        ],
    );
    let cli_preview = json(&preview_output);
    assert_eq!(cli_preview["schema"], CLEANUP_PREVIEW_SCHEMA);
    assert_eq!(cli_preview["status"], "ok");
    assert_eq!(cli_preview["dry_run"], true);
    assert_eq!(cli_preview["read_only"], true);
    assert_eq!(cli_preview["policy"]["profile"], "balanced");
    assert!(cli_preview["physical_savings_bytes"].is_null());
    assert_eq!(tree_hashes(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    // Materialize the exact same cutoff through the bounded maintenance API.
    let removed;
    {
        let mut store = Store::open_collector(&db).unwrap();
        let step = store.advance_retention_maintenance(eval).unwrap();
        removed = step.removed_observations;
        assert!(step.processed_batch && step.committed && step.completed);
        assert_eq!(step.cutoff_unix_ns, Some(cutoff));
        assert_eq!(
            removed,
            usize::try_from(report.logical_estimate.eligible_records).unwrap(),
            "preview eligible count must match actual logical removal"
        );
        let status = step.status.as_ref().unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Completed);
        assert_eq!(status.removed_observations, removed as u64);
        assert_eq!(status.batches_committed, 1);
        assert_eq!(status.cutoff_unix_ns, cutoff);
    }
    let reader = Store::open_read_only(&db).unwrap();
    let retained = reader
        .observations()
        .unwrap()
        .into_iter()
        .map(|(_, row)| row.event_id)
        .collect::<std::collections::BTreeSet<_>>();
    let expected = [
        "preview-boundary",
        "preview-recent-0",
        "preview-recent-1",
        "preview-recent-2",
        "preview-saved-task",
        "preview-pending",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(retained, expected);
    assert_eq!(
        reader.automatic_retention_status().unwrap().cutoff_unix_ns,
        cutoff
    );
    drop(reader);
    assert_eq!(retired_count(&db), report.logical_estimate.eligible_records);

    let after = inspect_cleanup_preview_at(&db, eval);
    assert_eq!(after.status, CleanupPreviewStatus::Ok);
    assert_eq!(after.logical_estimate.scanned_records, 6);
    assert_eq!(after.logical_estimate.eligible_records, 0);
    assert_eq!(after.logical_estimate.protected_records, 2);
    assert_eq!(after.logical_estimate.retained_records, 4);

    // Negative control: legacy unmanaged history with no policy/profile keeps
    // old rows in preview and idle maintenance removes nothing.
    let legacy = scratch.root.join("preview-legacy.sqlite");
    {
        let mut store = Store::open_collector(&legacy).unwrap();
        commit_observations(
            &mut store,
            "cursor-preview-legacy",
            &[
                activity("legacy-preview-old", "legacy-session", cutoff - HOUR_NS),
                activity("legacy-preview-recent", "legacy-session", cutoff + HOUR_NS),
            ],
        );
    }
    let legacy_report = inspect_cleanup_preview_at(&legacy, eval);
    assert_eq!(legacy_report.status, CleanupPreviewStatus::Ok);
    assert_eq!(
        legacy_report.policy.profile_state,
        ProfileState::LegacyUnmanaged
    );
    assert_eq!(legacy_report.logical_estimate.eligible_records, 0);
    assert_eq!(legacy_report.logical_estimate.unknown_protection_records, 2);
    assert_eq!(legacy_report.logical_estimate.retained_records, 0);
    {
        let mut store = Store::open_collector(&legacy).unwrap();
        let step = store.advance_retention_maintenance(eval).unwrap();
        assert!(!step.processed_batch && !step.committed);
        assert_eq!(step.removed_observations, 0);
    }
    assert_eq!(
        Store::open_read_only(&legacy)
            .unwrap()
            .observations()
            .unwrap()
            .len(),
        2
    );

    assert_eq!(tree_hashes(fixture.root()), provider_before);
}

#[cfg(unix)]
#[test]
fn v2_b07_preview_symlink_temp() {
    let scratch = Scratch::new("preview-symlink-temp");
    let db = scratch.db();
    let eval = unix_now_ns();
    let cutoff = eval - 7 * DAY_NS;

    {
        let mut store = Store::open_collector(&db).unwrap();
        commit_observations(
            &mut store,
            "cursor-preview-symlink-temp",
            &[
                activity("symlink-old-0", "symlink-old-session", cutoff - 2 * HOUR_NS),
                activity("symlink-old-1", "symlink-old-session", cutoff - HOUR_NS),
                activity("symlink-saved", "symlink-saved-session", cutoff - HOUR_NS),
                activity(
                    "symlink-pending",
                    "symlink-pending-session",
                    cutoff - HOUR_NS,
                ),
                activity("symlink-recent", "symlink-recent-session", cutoff + HOUR_NS),
            ],
        );
    }
    write_profile(&db, &StorageProfile::balanced());
    {
        let mut store = Store::open_collector(&db).unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(7 * DAY_NS),
            })
            .unwrap();
    }
    WorkspaceLedger::open(&db)
        .unwrap()
        .create_task(
            Some(&WorkspaceAnchor {
                harness_id: ExtensionId::parse(SOURCE).unwrap(),
                session_id: "symlink-saved-session".into(),
                worker_id: None,
                turn_id: None,
            }),
            "Synthetic symlink temp task",
            "Synthetic symlink temp note",
        )
        .unwrap();
    install_empty_pin_schema(&db);
    insert_pending_request(&db, SOURCE, "symlink-pending-session", "symlink-pending");
    remove_writer_lock(&db);

    let tmp_alias = scratch.root.join("tmp-alias");
    std::os::unix::fs::symlink(&scratch.tmp, &tmp_alias).unwrap();
    let preview_output = run_with_tmpdir(
        &scratch,
        &tmp_alias,
        &[
            "storage",
            "cleanup",
            "--dry-run",
            "--db",
            path(&db),
            "--json",
        ],
    );
    assert!(
        preview_output.status.success(),
        "preview with symlinked TMPDIR failed: status={:?} stdout={:?} stderr={:?}",
        preview_output.status.code(),
        String::from_utf8_lossy(&preview_output.stdout),
        String::from_utf8_lossy(&preview_output.stderr)
    );
    let preview = json(&preview_output);
    assert_eq!(preview["schema"], CLEANUP_PREVIEW_SCHEMA);
    assert_eq!(preview["status"], "ok");
    assert_eq!(preview["logical_estimate"]["scanned_records"], 5);
    assert_eq!(preview["logical_estimate"]["eligible_records"], 2);
    assert_eq!(preview["logical_estimate"]["protected_records"], 2);
    assert_eq!(preview["logical_estimate"]["retained_records"], 1);
    assert_eq!(preview["logical_estimate"]["unknown_protection_records"], 0);
    assert_eq!(preview["protection"]["saved_tasks"]["matched_records"], 1);
    assert_eq!(preview["protection"]["unresolved"]["matched_records"], 1);
    assert_eq!(preview["protection"]["record_protection_verified"], true);
    assert_temp_clean(&scratch);
}

#[test]
fn v2_b07_compact() {
    let fixture = FixtureRoot::build();
    let provider_before = tree_hashes(fixture.root());
    let scratch = Scratch::new("compact");
    let db = scratch.db();
    let eval = unix_now_ns();
    let cutoff = eval - 7 * DAY_NS;

    let category = "synthetic-compaction-payload-0123456789abcdefghijklmnopqrst";
    let mut rows = Vec::with_capacity(1200);
    for index in 0..1200usize {
        let mut row = activity(
            &format!("compact-old-{index:04}"),
            &format!("compact-session-{}", index % 7),
            cutoff - (index as u64 % 100 + 1) * HOUR_NS,
        );
        row.kind = ObservationKind::Activity {
            category: category.into(),
        };
        rows.push(row);
    }
    let mut recent = Vec::new();
    for index in 0..10usize {
        let mut row = activity(
            &format!("compact-recent-{index:02}"),
            &format!("compact-session-{}", index % 7),
            cutoff + (index as u64 + 1) * HOUR_NS,
        );
        row.kind = ObservationKind::Activity {
            category: category.into(),
        };
        recent.push(row);
    }
    {
        let mut store = Store::open_collector(&db).unwrap();
        commit_observations(&mut store, "cursor-compact", &rows);
        let cursor = store.source_cursor(SOURCE).unwrap();
        store
            .commit(SOURCE, cursor.as_deref(), "cursor-compact-recent", &recent)
            .unwrap();
    }
    write_profile(&db, &StorageProfile::balanced());
    {
        let mut store = Store::open_collector(&db).unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(7 * DAY_NS),
            })
            .unwrap();
    }
    let task = WorkspaceLedger::open(&db)
        .unwrap()
        .create_task(
            Some(&WorkspaceAnchor {
                harness_id: ExtensionId::parse(SOURCE).unwrap(),
                session_id: "compact-session-0".into(),
                worker_id: None,
                turn_id: None,
            }),
            "Synthetic compacted task",
            "Synthetic compacted note",
        )
        .unwrap();
    install_empty_pin_schema(&db);
    remove_writer_lock(&db);

    let mut batches = 0usize;
    let mut removed_total = 0usize;
    {
        let mut store = Store::open_collector(&db).unwrap();
        loop {
            let step = store.advance_retention_maintenance(eval).unwrap();
            batches += 1;
            assert!(batches <= 10);
            assert!(step.processed_batch);
            assert!(step.removed_observations <= 500);
            removed_total += step.removed_observations;
            if step.completed {
                assert_eq!(step.cutoff_unix_ns, Some(cutoff));
                break;
            }
        }
    }
    // The saved task protects compact-session-0, so its 172 old rows stay.
    assert_eq!(removed_total, 1028);
    assert_eq!(batches, 3);

    // Negative control: an active writer lease is refused without mutation.
    {
        let mut writer = Store::open_collector(&db).unwrap();
        let busy_before = tree_hashes(&scratch.root);
        let busy = run(
            &scratch,
            &["storage", "compact", "--db", path(&db), "--json"],
        );
        assert_eq!(busy.status.code(), Some(2));
        let busy_report = json(&busy);
        assert_eq!(busy_report["status"], "error");
        let reason = busy_report["reason"].as_str().unwrap();
        assert!(
            reason.contains("lease") || reason.contains("busy") || reason.contains("exclusive"),
            "unexpected busy refusal: {reason}"
        );
        assert_eq!(tree_hashes(&scratch.root), busy_before);
        writer
            .commit(
                SOURCE,
                Some("cursor-compact-recent"),
                "cursor-after-busy",
                &[activity(
                    "compact-after-busy",
                    "compact-session-0",
                    cutoff + 20 * HOUR_NS,
                )],
            )
            .unwrap();
    }

    let status_before_output = run_ok(
        &scratch,
        &["storage", "status", "--db", path(&db), "--json"],
    );
    let status_before = json(&status_before_output);
    assert_eq!(status_before["status"], "ok");
    assert_eq!(status_before["profile"]["profile"], "balanced");
    let before_main = fs::metadata(&db).unwrap().len();
    assert_eq!(status_before["files"]["main"]["bytes"], before_main);
    let before_total = status_before["footprint"]["raw_allocation_bytes"]
        .as_u64()
        .unwrap();
    let free_pages_before = status_before["database"]["free_pages"].as_u64().unwrap();
    assert!(
        free_pages_before > 0,
        "logical retention must leave reusable pages"
    );

    let caller_before = tree_hashes(&scratch.root);
    let dry_run_output = run_ok(
        &scratch,
        &[
            "storage",
            "compact",
            "--dry-run",
            "--db",
            path(&db),
            "--json",
        ],
    );
    let dry_run = json(&dry_run_output);
    assert_eq!(dry_run["schema"], COMPACTION_SCHEMA);
    assert_eq!(dry_run["status"], "ok");
    assert_eq!(dry_run["dry_run"], true);
    assert_eq!(dry_run["after_projected"], true);
    assert_eq!(dry_run["integrity_verified"], true);
    assert_eq!(dry_run["logical_equivalence_verified"], true);
    assert_eq!(dry_run["before"]["main_bytes"], before_main);
    assert!(
        dry_run["after"]["main_bytes"].as_u64().unwrap() < before_main,
        "dry-run must project physical reduction: {}",
        dry_run["after"]["main_bytes"]
    );
    assert_eq!(tree_hashes(&scratch.root), caller_before);
    assert_temp_clean(&scratch);

    // Public query snapshot before compaction.
    let before_public = public_state(&db, &task);
    let compact_output = run_ok(
        &scratch,
        &["storage", "compact", "--db", path(&db), "--json"],
    );
    let compact = json(&compact_output);
    assert_eq!(compact["schema"], COMPACTION_SCHEMA);
    assert_eq!(compact["status"], "ok");
    assert_eq!(compact["dry_run"], false);
    assert_eq!(compact["owner_only_permissions"], true);
    assert_eq!(compact["integrity_verified"], true);
    assert_eq!(compact["logical_equivalence_verified"], true);
    assert_eq!(compact["after_projected"], false);
    assert_eq!(compact["before"]["main_bytes"], before_main);
    let after_main = fs::metadata(&db).unwrap().len();
    assert_eq!(compact["after"]["main_bytes"], after_main);
    assert!(
        after_main < before_main,
        "compaction must shrink the history: {before_main} -> {after_main}"
    );
    let reclaimed = compact["reclaimed_bytes"].as_u64().unwrap();
    assert!(reclaimed > 0);
    assert_eq!(
        compact["before"]["total_bytes"].as_u64().unwrap()
            - compact["after"]["total_bytes"].as_u64().unwrap(),
        reclaimed
    );
    assert_eq!(file_mode(&fs::metadata(&db).unwrap()), 0o600);
    assert!(
        entries(&scratch.root)
            .iter()
            .all(|name| !name.starts_with(".agenturm-compact-")),
        "compaction staging must be cleaned"
    );
    assert_temp_clean(&scratch);

    let after_status_output = run_ok(
        &scratch,
        &["storage", "status", "--db", path(&db), "--json"],
    );
    let status_after = json(&after_status_output);
    assert_eq!(status_after["status"], "ok");
    assert_eq!(status_after["files"]["main"]["bytes"], after_main);
    let after_total = status_after["footprint"]["raw_allocation_bytes"]
        .as_u64()
        .unwrap();
    assert!(after_total < before_total);
    let free_pages_after = status_after["database"]["free_pages"].as_u64().unwrap();
    assert!(
        free_pages_after < free_pages_before,
        "compaction must reduce free pages: {free_pages_before} -> {free_pages_after}"
    );
    assert_eq!(public_state(&db, &task), before_public);

    println!(
        "v2_b07_compact metrics: removed_observations={removed_total} maintenance_batches={batches} before_main_bytes={before_main} after_main_bytes={after_main} reclaimed_bytes={reclaimed} before_total_bytes={} after_total_bytes={} status_raw_before={before_total} status_raw_after={after_total} free_pages_before={free_pages_before} free_pages_after={free_pages_after} retained_observations=11",
        compact["before"]["total_bytes"], compact["after"]["total_bytes"]
    );

    assert_eq!(tree_hashes(fixture.root()), provider_before);
}

#[test]
fn v2_b07_compatibility() {
    let fixture = FixtureRoot::build();
    let provider_before = tree_hashes(fixture.root());
    let scratch = Scratch::new("compat");

    // A legacy unmanaged history copied into a read-only directory.
    let ro_dir = scratch.root.join("readonly");
    fs::create_dir(&ro_dir).unwrap();
    let ro_db = ro_dir.join("history.sqlite");
    {
        let mut store = Store::open_collector(&ro_db).unwrap();
        commit_observations(
            &mut store,
            "cursor-legacy-ro",
            &[
                activity("legacy-ro-old", "legacy-ro-session", 1),
                activity("legacy-ro-recent", "legacy-ro-session", 10),
            ],
        );
    }
    // Read-only rollback-journal history opens without creating sidecars.
    {
        let connection = rusqlite::Connection::open(&ro_db).unwrap();
        let mode: String = connection
            .pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "delete");
    }
    remove_writer_lock(&ro_db);
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = sidecar(&ro_db, suffix);
        if sidecar.exists() {
            fs::remove_file(sidecar).unwrap();
        }
    }

    #[cfg(unix)]
    let mut restore = PermissionsGuard::default();
    let ro_files = entries(&ro_dir);
    #[cfg(unix)]
    for name in &ro_files {
        restore.record(&ro_dir.join(name));
    }
    #[cfg(unix)]
    restore.record(&ro_dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in &ro_files {
            fs::set_permissions(ro_dir.join(name), fs::Permissions::from_mode(0o444)).unwrap();
        }
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
    }
    let ro_hashes_before = tree_hashes(&ro_dir);
    let ro_entries_before = entries(&ro_dir);

    let reader = Store::open_read_only(&ro_db).unwrap();
    reader.check_history_integrity().unwrap();
    let observations = reader
        .query_observations(&ObservationQuery::latest(10))
        .unwrap();
    assert_eq!(observations.observations.len(), 2);
    let legacy_status = reader.automatic_retention_status().unwrap();
    assert_eq!(legacy_status.policy, None);
    assert_eq!(legacy_status.cutoff_unix_ns, 0);
    drop(reader);

    let status_output = run_ok(
        &scratch,
        &["storage", "status", "--db", path(&ro_db), "--json"],
    );
    let status = json(&status_output);
    assert_eq!(status["status"], "ok");
    assert_eq!(status["profile"]["state"], "legacy_unmanaged");
    assert_eq!(status["profile"]["managed"], false);
    assert_eq!(
        status["files"]["main"]["bytes"],
        fs::metadata(&ro_db).unwrap().len()
    );
    let preview_output = run_ok(
        &scratch,
        &[
            "storage",
            "cleanup",
            "--dry-run",
            "--db",
            path(&ro_db),
            "--json",
        ],
    );
    let preview = json(&preview_output);
    assert_eq!(preview["status"], "ok");
    assert_eq!(preview["policy"]["profile_state"], "legacy_unmanaged");
    assert_eq!(preview["policy"]["managed"], false);
    assert_eq!(preview["logical_estimate"]["eligible_records"], 0);
    assert_eq!(preview["logical_estimate"]["unknown_protection_records"], 2);
    assert_eq!(preview["logical_estimate"]["retained_records"], 0);
    assert!(preview["physical_savings_bytes"].is_null());
    assert_eq!(tree_hashes(&ro_dir), ro_hashes_before);
    assert_eq!(entries(&ro_dir), ro_entries_before);
    assert_temp_clean(&scratch);
    #[cfg(unix)]
    drop(restore);

    // Legacy unmarked age policy is disabled by managed startup without
    // activating deletion or rolling the established cutoff backwards.
    let legacy_control = scratch.root.join("legacy-control.sqlite");
    {
        let mut store = Store::open_collector(&legacy_control).unwrap();
        commit_observations(
            &mut store,
            "cursor-legacy-control",
            &[
                activity("legacy-control-pruned", "legacy-control-session", 1),
                activity("legacy-control-kept", "legacy-control-session", 100),
            ],
        );
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(10),
            })
            .unwrap();
        let outcome = store.apply_automatic_retention(30).unwrap().unwrap();
        assert_eq!(outcome.removed_observations, 1);
        assert_eq!(outcome.cutoff_unix_ns, 20);
    }
    write_unmarked_policy(
        &legacy_control,
        AutomaticRetentionPolicy {
            max_age_ns: Some(10),
        },
    );
    {
        let mut store = Store::open_collector(&legacy_control).unwrap();
        commit_observations(
            &mut store,
            "cursor-legacy-control-later",
            &[activity(
                "legacy-control-after-cutoff",
                "legacy-control-session",
                50,
            )],
        );
    }
    let config = write_host_config(&scratch);
    run_ok(
        &scratch,
        &[
            "collect",
            "--config",
            path(&config),
            "--db",
            path(&legacy_control),
        ],
    );
    let legacy_status = json(run_ok(
        &scratch,
        &["retention", "status", "--db", path(&legacy_control)],
    ));
    assert!(legacy_status["policy"]["max_age_ns"].is_null());
    assert_eq!(legacy_status["cutoff_unix_ns"], 20);
    let legacy_run = json(run_ok(
        &scratch,
        &["retention", "run", "--db", path(&legacy_control)],
    ));
    assert!(legacy_run["outcome"].is_null());
    assert_eq!(legacy_run["status"]["cutoff_unix_ns"], 20);
    {
        let reader = Store::open_read_only(&legacy_control).unwrap();
        let ids = reader
            .observations()
            .unwrap()
            .into_iter()
            .map(|(_, row)| row.event_id)
            .collect::<Vec<_>>();
        assert!(ids.contains(&"legacy-control-after-cutoff".to_owned()));
        assert!(!ids.contains(&"legacy-control-pruned".to_owned()));
    }
    {
        let mut store = Store::open_collector(&legacy_control).unwrap();
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(100),
            })
            .unwrap();
        assert!(store.apply_automatic_retention(31).unwrap().is_none());
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            20
        );
    }

    assert_eq!(tree_hashes(fixture.root()), provider_before);
}

fn public_state(db: &Path, task: &agenturm_store::SavedTask) -> PublicState {
    let store = Store::open_read_only(db).unwrap();
    store.check_history_integrity().unwrap();
    let observations = store
        .query_observations(&ObservationQuery::latest(100))
        .unwrap();
    let all = store.observations().unwrap();
    let cursor = store.source_cursor(SOURCE).unwrap();
    let retention = store.automatic_retention_status().unwrap();
    let identity = store.history_identity().unwrap();
    let tasks = WorkspaceLedger::open(db)
        .unwrap()
        .list_tasks(10, None)
        .unwrap()
        .items;
    assert_eq!(tasks, vec![task.clone()]);
    PublicState {
        observations,
        all,
        cursor,
        retention,
        identity,
    }
}

#[derive(Debug, Eq, PartialEq)]
struct PublicState {
    observations: agenturm_kernel::ObservationPage,
    all: Vec<(String, agenturm_store::StoredObservation)>,
    cursor: Option<String>,
    retention: agenturm_store::AutomaticRetentionStatus,
    identity: String,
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
            "agenturm-storage-v2-immediate-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(&root).unwrap();
        let home = root.join("home");
        let state = root.join("state");
        let tmp = root.join("tmp");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&state).unwrap();
        fs::create_dir(&tmp).unwrap();
        Self {
            root,
            home,
            state,
            tmp,
        }
    }

    fn db(&self) -> PathBuf {
        self.root.join("history.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run(scratch: &Scratch, args: &[&str]) -> Output {
    run_with_tmpdir(scratch, &scratch.tmp, args)
}

fn run_with_tmpdir(scratch: &Scratch, tmpdir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args(args)
        .env_clear()
        .env("HOME", &scratch.home)
        .env("XDG_STATE_HOME", &scratch.state)
        .env("TMPDIR", tmpdir)
        .env("PATH", "")
        .output()
        .unwrap()
}

fn run_ok(scratch: &Scratch, args: &[&str]) -> Output {
    let output = run(scratch, args);
    assert!(
        output.status.success(),
        "agenturm {:?} failed: status={:?} stdout={:?} stderr={:?}",
        args,
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn json(output: impl std::borrow::Borrow<Output>) -> Value {
    let output = output.borrow();
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON ({error}): stdout={:?} stderr={:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn write_host_config(scratch: &Scratch) -> PathBuf {
    let config = scratch.root.join("collect-host.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "host": {"source_id": "host.fixture", "interval_ms": 1000}
        }))
        .unwrap(),
    )
    .unwrap();
    config
}

fn unix_now_ns() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap()
}

fn activity(event_id: &str, session_id: &str, observed_at_unix_ns: u64) -> Observation {
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: event_id.into(),
        revision: 0,
        identity: ObservationIdentity::session(session_id),
        observed_at_unix_ns,
        kind: ObservationKind::Activity {
            category: "work".into(),
        },
    }
}

fn commit_observations(store: &mut Store, next_cursor: &str, rows: &[Observation]) {
    let cursor = store.source_cursor(SOURCE).unwrap();
    let outcome = store
        .commit(SOURCE, cursor.as_deref(), next_cursor, rows)
        .unwrap();
    assert_eq!(outcome.inserted, rows.len());
}

fn write_profile(db: &Path, profile: &StorageProfile) {
    let connection = rusqlite::Connection::open(db).unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![STORAGE_PROFILE_METADATA_KEY, profile.to_json().unwrap()],
        )
        .unwrap();
}

fn write_unmarked_policy(db: &Path, policy: AutomaticRetentionPolicy) {
    let connection = rusqlite::Connection::open(db).unwrap();
    connection
        .execute(
            "DELETE FROM agenturm_store_meta WHERE key = 'automatic_retention_origin'",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES ('automatic_retention', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [serde_json::to_string(&policy).unwrap()],
        )
        .unwrap();
}

fn install_empty_pin_schema(db: &Path) {
    let store = Store::open(db).unwrap();
    let identity = store.history_identity().unwrap();
    drop(store);
    let workspace = WorkspaceLedger::open(db).unwrap();
    let task = workspace
        .create_task(None, "Synthetic fixture initialization", "fixture only")
        .unwrap();
    assert!(workspace.delete_task(task.id).unwrap());
    drop(workspace);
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

fn retired_count(db: &Path) -> u64 {
    let connection =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_retired_observations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    u64::try_from(count).unwrap()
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
        "private temporary directory was not cleaned up"
    );
}

fn tree_hashes(root: &Path) -> BTreeMap<String, String> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            assert!(
                !metadata.file_type().is_symlink(),
                "unexpected symlink in synthetic fixture: {}",
                path.display()
            );
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file() {
                assert!(
                    metadata.len() <= 16 * 1024 * 1024,
                    "synthetic fixture file exceeds bounded read: {}",
                    path.display()
                );
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let digest = Sha256::digest(fs::read(&path).unwrap());
                files.push((relative, format!("{digest:x}")));
            }
        }
    }
    files.into_iter().collect()
}

fn path(value: &Path) -> &str {
    value.to_str().unwrap()
}

fn file_mode(metadata: &fs::Metadata) -> u32 {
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

#[cfg(unix)]
#[derive(Default)]
struct PermissionsGuard {
    entries: Vec<(PathBuf, u32)>,
}

#[cfg(unix)]
impl PermissionsGuard {
    fn record(&mut self, path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        self.entries.push((path.to_path_buf(), mode));
    }
}

#[cfg(unix)]
impl Drop for PermissionsGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        for (path, mode) in &self.entries {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(*mode));
        }
    }
}
