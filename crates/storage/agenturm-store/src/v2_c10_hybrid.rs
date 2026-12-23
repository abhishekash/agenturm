//! Isolated opt-in evaluation of the test-only hybrid session index.
//!
//! This runner creates five stores from the same deterministic A01 producer
//! fixture per profile: the indexed legacy schema-35 V1 store, the default
//! schema-36 compact candidate, a compact candidate configured with the
//! test-only hybrid session index before identical admission, and separate
//! copies of the sealed default candidate converted to hybrid after admission
//! (one uncheckpointed control and one checked WAL-checkpoint experiment).
//! It never enables a production schema, migration, or Store dispatch path.

use super::SyntheticCandidateFixture;
use super::*;
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CommitOutcome, CompactStore, ObservationBatch, ObservationIdentity, ObservationKind,
    SessionQuery, Store, StoredObservation, StoredScope,
};
use rusqlite::Connection;

const HYBRID_EVALUATION_SCHEMA: &str = "agenturm-storage-v2-c10-hybrid-evaluation/1";
const OWNER_DECISION: &str = "2026-12-23: approve development and isolated opt-in evaluation of hybrid session index; do not promote unconditionally, waive C10, or change default durable schema";

#[test]
#[ignore = "isolated opt-in hybrid evaluation writes retained synthetic DB/WAL/SHM evidence; set AGENTURM_C10_OUTPUT_DIR"]
fn c10_hybrid_evaluation_runner() {
    let page_size = page_size_from_environment();
    let page_size_diagnostic_only = page_size != DEFAULT_SQLITE_PAGE_SIZE
        || std::env::var_os("AGENTURM_C10_PAGE_SIZE_BYTES").is_some();
    let output_root = reserve_output_root();
    let admission_order = AdmissionOrder::from_environment();
    let work_root = output_root.join(".working");
    create_private_dir(&work_root);
    let mut profile_reports = Vec::new();

    for profile in PROFILES {
        let evidence = evaluate_hybrid_profile(
            &output_root,
            &work_root,
            profile,
            page_size,
            page_size_diagnostic_only,
            admission_order,
        );
        profile_reports.push(evidence);
        write_hybrid_report(&output_root, &profile_reports);
    }

    write_hybrid_report(&output_root, &profile_reports);
    fs::remove_dir_all(&work_root)
        .expect("remove task-owned working databases after sealing evaluation snapshots");
    println!(
        "C10 hybrid evaluation evidence: {}",
        output_root.join("report.json").display()
    );
}

fn evaluate_hybrid_profile(
    output_root: &Path,
    work_root: &Path,
    profile: Profile,
    page_size: u32,
    page_size_diagnostic_only: bool,
    admission_order: AdmissionOrder,
) -> Value {
    let work = work_root.join(profile.name);
    let v1_work = work.join("v1");
    let default_work = work.join("default-compact");
    let hybrid_work = work.join("hybrid-compact");
    create_private_dir(&work);
    create_private_dir(&v1_work);
    create_private_dir(&default_work);
    create_private_dir(&hybrid_work);
    let v1_path = v1_work.join("history.sqlite");
    let default_path = default_work.join("history.sqlite");
    let hybrid_path = hybrid_work.join("history.sqlite");

    let mut v1 = Store::open_fresh_with_page_size(&v1_path, page_size)
        .expect("open new writable indexed legacy V1 fixture with matched page size");
    let v1_page_size: i64 = pragma(&v1.connection, "page_size");
    assert_eq!(
        v1_page_size,
        i64::from(page_size),
        "V1 page size must be set before schema initialization"
    );
    v1.connection
        .pragma_update(None, "wal_autocheckpoint", 0)
        .expect("disable V1 automatic WAL checkpoint");
    let v1_checkpoint: i64 = v1
        .connection
        .pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))
        .expect("read V1 automatic checkpoint setting");
    assert_eq!(v1_checkpoint, 0);

    let created_default =
        SyntheticCandidateFixture::create_new_disk_with_page_size(&default_path, page_size)
            .expect("create disk default compact candidate with matched page size");
    drop(created_default);
    let mut default_compact = SyntheticCandidateFixture::open_existing_disk(&default_path)
        .expect("open default compact candidate through its validated lifecycle");
    let default_page_size: i64 = pragma(default_compact.diagnostic_connection(), "page_size");
    assert_eq!(
        default_page_size,
        i64::from(page_size),
        "default compact page size must be set before schema initialization"
    );
    assert_eq!(
        v1_page_size, default_page_size,
        "refusing to compare databases with mismatched page sizes"
    );

    let created_hybrid =
        SyntheticCandidateFixture::create_new_disk_with_page_size(&hybrid_path, page_size)
            .expect("create disk hybrid compact candidate with matched page size");
    drop(created_hybrid);
    let mut hybrid_compact = SyntheticCandidateFixture::open_existing_disk(&hybrid_path)
        .expect("open hybrid compact candidate through its validated lifecycle");
    hybrid_compact
        .configure_hybrid_session_index_for_test()
        .expect("install test-only hybrid session index before identical A01 admission");
    let hybrid_page_size: i64 = pragma(hybrid_compact.diagnostic_connection(), "page_size");
    assert_eq!(
        hybrid_page_size,
        i64::from(page_size),
        "hybrid compact page size must be set before schema initialization"
    );
    assert_eq!(
        v1_page_size, hybrid_page_size,
        "refusing to compare databases with mismatched page sizes"
    );

    let mut batches = 0usize;
    let mut admitted_observations = 0usize;
    let mut maximum_time = 0u64;
    let mut blockers = Vec::new();
    let mut expected_projection = Vec::new();
    let mut combined_projection_digest = Sha256::new();
    for source_id in A01_SOURCE_IDS {
        let source_root = work.join(source_id);
        let mut projection = ProjectionDigest::new(source_id);
        let source_records = run_a01_source(profile, source_id, &source_root, |batch| {
            assert_eq!(batch.source_id, source_id);
            assert!(
                batch
                    .observations
                    .iter()
                    .all(|observation| observation.identity.scope == StoredScope::Session)
            );
            maximum_time = maximum_time.max(
                batch
                    .observations
                    .iter()
                    .map(|observation| observation.observed_at_unix_ns)
                    .max()
                    .unwrap_or(0),
            );
            for observation in &batch.observations {
                projection.update(observation, &mut combined_projection_digest);
            }

            let v1_outcome = v1
                .commit_batch(&batch)
                .expect("admit A01 batch to indexed legacy V1");
            let default_outcome = match admission_order {
                AdmissionOrder::ProducerBatch => default_compact.admit_batch(&batch),
                AdmissionOrder::SessionIndexLocality => {
                    default_compact.admit_batch_session_locality(&batch)
                }
            }
            .expect("admit identical A01 batch to default compact candidate");
            let hybrid_outcome = match admission_order {
                AdmissionOrder::ProducerBatch => hybrid_compact.admit_batch(&batch),
                AdmissionOrder::SessionIndexLocality => {
                    hybrid_compact.admit_batch_session_locality(&batch)
                }
            }
            .expect("admit identical A01 batch to hybrid compact candidate");
            let inserted = match v1_outcome {
                CommitOutcome::Committed { inserted } => inserted,
                CommitOutcome::Replay => panic!("fresh V1 run unexpectedly replayed a batch"),
            };
            assert!(
                matches!(default_outcome, AdmissionOutcome::Committed { .. }),
                "fresh default compact run unexpectedly replayed a batch"
            );
            assert!(
                matches!(hybrid_outcome, AdmissionOutcome::Committed { .. }),
                "fresh hybrid compact run unexpectedly replayed a batch"
            );
            assert_eq!(default_outcome.inserted(), inserted);
            assert_eq!(hybrid_outcome.inserted(), inserted);
            assert_eq!(inserted, batch.observations.len());
            admitted_observations += inserted;
            batches += 1;
        });
        assert_eq!(source_records, profile.per_source());
        let actual = projection.finish();
        let expected = expected_projection_contract(profile, source_id);
        let matches = actual["logical_sha256"] == expected["logical_sha256"]
            && actual["rows"] == expected["rows"]
            && actual["by_kind"] == expected["by_kind"];
        if !matches {
            blockers.push(format!(
                "A01 expected.py projection mismatch for {source_id}: actual {actual}, expected {expected}"
            ));
        }
        expected_projection.push(json!({
            "source_id": source_id,
            "actual": actual,
            "expected": expected,
            "matched": matches,
        }));
    }
    let actual_fixture_logical_sha256 = format!("{:x}", combined_projection_digest.finalize());
    let expected_fixture = expected_full_projection_contract(profile);
    let fixture_logical_digest_matched =
        actual_fixture_logical_sha256 == expected_fixture["logical_sha256"];
    if !fixture_logical_digest_matched {
        blockers.push(format!(
            "A01 full-fixture logical digest mismatch: actual {actual_fixture_logical_sha256}, expected {}",
            expected_fixture["logical_sha256"]
        ));
    }
    if admitted_observations != profile.observations {
        blockers.push(format!(
            "admitted observation rows were {admitted_observations}, expected {}",
            profile.observations
        ));
    }

    let end_unix_ns = maximum_time
        .checked_add(USAGE_DAY_NS)
        .expect("A01 usage query end timestamp");
    let usage_query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: None,
        end_unix_ns,
    };
    let v1_inventory = database_inventory(&v1.connection);
    let default_inventory = database_inventory(default_compact.diagnostic_connection());
    audit_engine_inventory("V1", &v1_inventory, profile, batches, &mut blockers);
    audit_engine_inventory(
        "default compact",
        &default_inventory,
        profile,
        batches,
        &mut blockers,
    );
    if v1_inventory["retention_state"] != default_inventory["retention_state"] {
        blockers.push("V1 and default compact retention states differ".to_owned());
    }
    let default_index_accounting = session_index_accounting(
        default_compact.diagnostic_connection(),
        SessionIndexPath::FullOrder,
    );

    let history_default = verify_observation_pages(&v1, &default_compact, profile.observations);
    let session_history_default =
        verify_session_observation_pages(&v1, &default_compact, profile.observations);
    let sessions_default = verify_sessions(&v1, &default_compact, profile.sessions);
    let usage_default = verify_usage(&v1, &default_compact, &usage_query);
    let standard_usage_diagnostic = (profile.name == "standard"
        && std::env::var_os("AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC").as_deref()
            == Some(std::ffi::OsStr::new("1")))
    .then(|| measure_standard_usage(&v1, &default_compact, &usage_query));
    append_check_blockers(
        "default compact C07 history",
        &history_default,
        &mut blockers,
    );
    append_check_blockers(
        "default compact C07 session-scoped history",
        &session_history_default,
        &mut blockers,
    );
    append_check_blockers(
        "default compact C08 roster",
        &sessions_default,
        &mut blockers,
    );
    append_check_blockers("default compact C09 usage", &usage_default, &mut blockers);
    let default_read_equivalence = json!({
        "all_surfaces_matched": history_default["matched"] == true
            && session_history_default["matched"] == true
            && sessions_default["matched"] == true
            && usage_default["matched"] == true,
        "all_surfaces_complete": history_default["complete"] == true
            && session_history_default["complete"] == true
            && sessions_default["complete"] == true
            && usage_default["complete"] == true,
        "c07_observation_history": history_default,
        "c07_session_scoped_observation_history": session_history_default,
        "c08_session_roster": sessions_default,
        "c09_usage_projection": usage_default,
    });

    let hybrid_inventory = database_inventory(hybrid_compact.diagnostic_connection());
    audit_engine_inventory(
        "hybrid compact",
        &hybrid_inventory,
        profile,
        batches,
        &mut blockers,
    );
    if v1_inventory["retention_state"] != hybrid_inventory["retention_state"] {
        blockers.push("V1 and hybrid compact retention states differ".to_owned());
    }
    let (hybrid_index_accounting, hybrid_read_equivalence, hybrid_standard_usage_diagnostic) = {
        let _hybrid_query = crate::v2_history::use_hybrid_session_index_for_test();
        let history_hybrid = verify_observation_pages(&v1, &hybrid_compact, profile.observations);
        let session_history_hybrid =
            verify_session_observation_pages(&v1, &hybrid_compact, profile.observations);
        let sessions_hybrid = verify_sessions(&v1, &hybrid_compact, profile.sessions);
        let usage_hybrid = verify_usage(&v1, &hybrid_compact, &usage_query);
        let standard_usage_diagnostic_hybrid = (profile.name == "standard"
            && std::env::var_os("AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC").as_deref()
                == Some(std::ffi::OsStr::new("1")))
        .then(|| measure_standard_usage(&v1, &hybrid_compact, &usage_query));
        append_check_blockers("hybrid C07 history", &history_hybrid, &mut blockers);
        append_check_blockers(
            "hybrid C07 session-scoped history",
            &session_history_hybrid,
            &mut blockers,
        );
        append_check_blockers("hybrid C08 roster", &sessions_hybrid, &mut blockers);
        append_check_blockers("hybrid C09 usage", &usage_hybrid, &mut blockers);
        let index_accounting = session_index_accounting(
            hybrid_compact.diagnostic_connection(),
            SessionIndexPath::HybridPromoted,
        );
        let read_equivalence = json!({
            "all_surfaces_matched": history_hybrid["matched"] == true
                && session_history_hybrid["matched"] == true
                && sessions_hybrid["matched"] == true
                && usage_hybrid["matched"] == true,
            "all_surfaces_complete": history_hybrid["complete"] == true
                && session_history_hybrid["complete"] == true
                && sessions_hybrid["complete"] == true
                && usage_hybrid["complete"] == true,
            "c07_observation_history": history_hybrid,
            "c07_session_scoped_observation_history": session_history_hybrid,
            "c08_session_roster": sessions_hybrid,
            "c09_usage_projection": usage_hybrid,
        });
        (
            index_accounting,
            read_equivalence,
            standard_usage_diagnostic_hybrid,
        )
    };

    let v1_snapshot = output_root.join(profile.name).join("v1");
    let default_snapshot = output_root.join(profile.name).join("default-compact");
    let hybrid_snapshot = output_root.join(profile.name).join("hybrid-compact");
    let hybrid_migrated_snapshot = output_root
        .join(profile.name)
        .join("hybrid-migrated-compact");
    let hybrid_migrated_checkpointed_snapshot = output_root
        .join(profile.name)
        .join("hybrid-migrated-checkpointed-compact");
    create_private_dir(&output_root.join(profile.name));
    create_private_dir(&v1_snapshot);
    create_private_dir(&default_snapshot);
    create_private_dir(&hybrid_snapshot);
    create_private_dir(&hybrid_migrated_snapshot);
    create_private_dir(&hybrid_migrated_checkpointed_snapshot);
    let default_roster_digest = default_read_equivalence["c08_session_roster"]["logical_sha256"]
        .as_str()
        .expect("default roster digest")
        .to_owned();
    seal_sqlite_files(&v1_path, &v1_snapshot);
    seal_sqlite_files(&default_path, &default_snapshot);
    seal_sqlite_files(&hybrid_path, &hybrid_snapshot);
    drop(default_compact);
    drop(hybrid_compact);

    let migrated_work = work.join("hybrid-migrated");
    let migrated_path = restore_sealed_files(&default_snapshot, &migrated_work);
    let mut hybrid_migrated = SyntheticCandidateFixture::open_existing_disk(&migrated_path)
        .expect("pre-migration copy must reopen through validated default compact lifecycle");
    let pre_migration_inventory = database_inventory(hybrid_migrated.diagnostic_connection());
    let pre_migration_roster_digest = value_sha256(
        &hybrid_migrated
            .query_sessions(&SessionQuery::latest(256))
            .expect("read pre-migration default compact roster"),
    );
    hybrid_migrated
        .configure_hybrid_session_index_for_test()
        .expect("install test-only hybrid session index on pre-migration copy");
    let hybrid_migrated_inventory = database_inventory(hybrid_migrated.diagnostic_connection());
    audit_engine_inventory(
        "hybrid migrated compact",
        &hybrid_migrated_inventory,
        profile,
        batches,
        &mut blockers,
    );
    if v1_inventory["retention_state"] != hybrid_migrated_inventory["retention_state"] {
        blockers.push("V1 and hybrid migrated compact retention states differ".to_owned());
    }

    let (
        hybrid_migrated_index_accounting,
        hybrid_migrated_read_equivalence,
        hybrid_migrated_standard_usage_diagnostic,
    ) = {
        let _hybrid_query = crate::v2_history::use_hybrid_session_index_for_test();
        let history_hybrid_migrated =
            verify_observation_pages(&v1, &hybrid_migrated, profile.observations);
        let session_history_hybrid_migrated =
            verify_session_observation_pages(&v1, &hybrid_migrated, profile.observations);
        let sessions_hybrid_migrated = verify_sessions(&v1, &hybrid_migrated, profile.sessions);
        let usage_hybrid_migrated = verify_usage(&v1, &hybrid_migrated, &usage_query);
        let standard_usage_diagnostic_hybrid_migrated = (profile.name == "standard"
            && std::env::var_os("AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC").as_deref()
                == Some(std::ffi::OsStr::new("1")))
        .then(|| measure_standard_usage(&v1, &hybrid_migrated, &usage_query));
        append_check_blockers(
            "hybrid migrated C07 history",
            &history_hybrid_migrated,
            &mut blockers,
        );
        append_check_blockers(
            "hybrid migrated C07 session-scoped history",
            &session_history_hybrid_migrated,
            &mut blockers,
        );
        append_check_blockers(
            "hybrid migrated C08 roster",
            &sessions_hybrid_migrated,
            &mut blockers,
        );
        append_check_blockers(
            "hybrid migrated C09 usage",
            &usage_hybrid_migrated,
            &mut blockers,
        );
        let index_accounting = session_index_accounting(
            hybrid_migrated.diagnostic_connection(),
            SessionIndexPath::HybridPromoted,
        );
        let read_equivalence = json!({
            "all_surfaces_matched": history_hybrid_migrated["matched"] == true
                && session_history_hybrid_migrated["matched"] == true
                && sessions_hybrid_migrated["matched"] == true
                && usage_hybrid_migrated["matched"] == true,
            "all_surfaces_complete": history_hybrid_migrated["complete"] == true
                && session_history_hybrid_migrated["complete"] == true
                && sessions_hybrid_migrated["complete"] == true
                && usage_hybrid_migrated["complete"] == true,
            "c07_observation_history": history_hybrid_migrated,
            "c07_session_scoped_observation_history": session_history_hybrid_migrated,
            "c08_session_roster": sessions_hybrid_migrated,
            "c09_usage_projection": usage_hybrid_migrated,
        });
        (
            index_accounting,
            read_equivalence,
            standard_usage_diagnostic_hybrid_migrated,
        )
    };
    seal_sqlite_files(&migrated_path, &hybrid_migrated_snapshot);
    drop(hybrid_migrated);

    // Keep the existing in-place conversion above as the uncheckpointed
    // control. The checkpoint experiment starts from a second pristine copy
    // of the same sealed default compact history for each profile.
    let checkpointed_migrated_work = work.join("hybrid-migrated-checkpointed");
    let checkpointed_migrated_path =
        restore_sealed_files(&default_snapshot, &checkpointed_migrated_work);
    let mut hybrid_migrated_checkpointed =
        SyntheticCandidateFixture::open_existing_disk(&checkpointed_migrated_path)
            .expect("checkpoint arm must reopen its default compact source through validation");
    let checkpointed_pre_migration_inventory =
        database_inventory(hybrid_migrated_checkpointed.diagnostic_connection());
    let checkpointed_pre_migration_roster_digest = value_sha256(
        &hybrid_migrated_checkpointed
            .query_sessions(&SessionQuery::latest(256))
            .expect("read checkpoint arm pre-migration default roster"),
    );
    let checkpointed_pre_migration_roster_matched =
        checkpointed_pre_migration_roster_digest == default_roster_digest;
    let mut checkpoint_experiment_blockers = Vec::new();
    if !checkpointed_pre_migration_roster_matched {
        checkpoint_experiment_blockers.push(
            "checkpoint arm pre-migration default roster digest differs from the untouched default snapshot"
                .to_owned(),
        );
    }
    hybrid_migrated_checkpointed
        .configure_hybrid_session_index_for_test()
        .expect("install test-only hybrid session index on checkpoint arm copy");
    let checkpointed_conversion_inventory =
        database_inventory(hybrid_migrated_checkpointed.diagnostic_connection());

    // This is the only open connection to the checkpoint-arm database, all
    // query helpers/statements above have returned, and there is no active
    // conversion transaction when SQLite truncates its WAL.
    let wal_checkpoint =
        wal_checkpoint_truncate(hybrid_migrated_checkpointed.diagnostic_connection());
    if wal_checkpoint["strictly_validated"] != true {
        checkpoint_experiment_blockers.push(format!(
            "PRAGMA wal_checkpoint(TRUNCATE) did not return the required (0, 0, 0) tuple: {wal_checkpoint}"
        ));
    }
    let checkpointed_inventory =
        database_inventory(hybrid_migrated_checkpointed.diagnostic_connection());
    let checkpointed_sqlite_checks =
        check_hybrid_sqlite_integrity(hybrid_migrated_checkpointed.diagnostic_connection());
    if checkpointed_sqlite_checks["passed"] != true {
        checkpoint_experiment_blockers.push(format!(
            "checkpointed hybrid SQLite integrity/object checks failed: {checkpointed_sqlite_checks}"
        ));
    }
    seal_sqlite_files(
        &checkpointed_migrated_path,
        &hybrid_migrated_checkpointed_snapshot,
    );
    drop(hybrid_migrated_checkpointed);

    // The test-only reopen seam keeps the production candidate-shape validator
    // unchanged and unavailable for this deliberately non-production schema.
    let hybrid_migrated_checkpointed =
        SyntheticCandidateFixture::open_hybrid_c10_for_test(&checkpointed_migrated_path)
            .expect("reopen checkpointed C10 hybrid copy through the narrow test-only seam");
    let hybrid_migrated_checkpointed_inventory =
        database_inventory(hybrid_migrated_checkpointed.diagnostic_connection());
    audit_engine_inventory(
        "hybrid migrated checkpointed compact",
        &hybrid_migrated_checkpointed_inventory,
        profile,
        batches,
        &mut checkpoint_experiment_blockers,
    );
    if v1_inventory["retention_state"] != hybrid_migrated_checkpointed_inventory["retention_state"]
    {
        checkpoint_experiment_blockers
            .push("V1 and checkpointed hybrid compact retention states differ".to_owned());
    }
    let (
        hybrid_migrated_checkpointed_index_accounting,
        hybrid_migrated_checkpointed_read_equivalence,
        hybrid_migrated_checkpointed_standard_usage_diagnostic,
    ) = {
        let _hybrid_query = crate::v2_history::use_hybrid_session_index_for_test();
        let history_hybrid_checkpointed =
            verify_observation_pages(&v1, &hybrid_migrated_checkpointed, profile.observations);
        let session_history_hybrid_checkpointed = verify_session_observation_pages(
            &v1,
            &hybrid_migrated_checkpointed,
            profile.observations,
        );
        let sessions_hybrid_checkpointed =
            verify_sessions(&v1, &hybrid_migrated_checkpointed, profile.sessions);
        let usage_hybrid_checkpointed =
            verify_usage(&v1, &hybrid_migrated_checkpointed, &usage_query);
        let standard_usage_diagnostic_hybrid_checkpointed = (profile.name == "standard"
            && std::env::var_os("AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC").as_deref()
                == Some(std::ffi::OsStr::new("1")))
        .then(|| measure_standard_usage(&v1, &hybrid_migrated_checkpointed, &usage_query));
        append_check_blockers(
            "checkpointed hybrid C07 history",
            &history_hybrid_checkpointed,
            &mut checkpoint_experiment_blockers,
        );
        append_check_blockers(
            "checkpointed hybrid C07 session-scoped history",
            &session_history_hybrid_checkpointed,
            &mut checkpoint_experiment_blockers,
        );
        append_check_blockers(
            "checkpointed hybrid C08 roster",
            &sessions_hybrid_checkpointed,
            &mut checkpoint_experiment_blockers,
        );
        append_check_blockers(
            "checkpointed hybrid C09 usage",
            &usage_hybrid_checkpointed,
            &mut checkpoint_experiment_blockers,
        );
        let index_accounting = session_index_accounting(
            hybrid_migrated_checkpointed.diagnostic_connection(),
            SessionIndexPath::HybridPromoted,
        );
        let read_equivalence = json!({
            "all_surfaces_matched": history_hybrid_checkpointed["matched"] == true
                && session_history_hybrid_checkpointed["matched"] == true
                && sessions_hybrid_checkpointed["matched"] == true
                && usage_hybrid_checkpointed["matched"] == true,
            "all_surfaces_complete": history_hybrid_checkpointed["complete"] == true
                && session_history_hybrid_checkpointed["complete"] == true
                && sessions_hybrid_checkpointed["complete"] == true
                && usage_hybrid_checkpointed["complete"] == true,
            "c07_observation_history": history_hybrid_checkpointed,
            "c07_session_scoped_observation_history": session_history_hybrid_checkpointed,
            "c08_session_roster": sessions_hybrid_checkpointed,
            "c09_usage_projection": usage_hybrid_checkpointed,
        });
        (
            index_accounting,
            read_equivalence,
            standard_usage_diagnostic_hybrid_checkpointed,
        )
    };
    let checkpointed_roster_digest =
        hybrid_migrated_checkpointed_read_equivalence["c08_session_roster"]["logical_sha256"]
            .as_str()
            .expect("checkpointed C08 roster digest")
            .to_owned();
    let checkpointed_roster_matches_default = checkpointed_roster_digest == default_roster_digest;
    if !checkpointed_roster_matches_default {
        checkpoint_experiment_blockers.push(
            "post-checkpoint typed C08 roster digest differs from the untouched default roster"
                .to_owned(),
        );
    }
    drop(hybrid_migrated_checkpointed);
    drop(v1);

    let v1_sealed_rows = verify_sealed_snapshot(&v1_snapshot.join("history.sqlite"));
    let default_sealed_rows = verify_sealed_snapshot(&default_snapshot.join("history.sqlite"));
    let hybrid_sealed_rows = verify_sealed_snapshot(&hybrid_snapshot.join("history.sqlite"));
    let hybrid_migrated_sealed_rows =
        verify_sealed_snapshot(&hybrid_migrated_snapshot.join("history.sqlite"));
    let hybrid_migrated_checkpointed_sealed_rows =
        verify_sealed_snapshot(&hybrid_migrated_checkpointed_snapshot.join("history.sqlite"));
    for (engine, rows) in [
        ("V1", &v1_sealed_rows),
        ("default compact", &default_sealed_rows),
        ("hybrid compact", &hybrid_sealed_rows),
        ("hybrid migrated compact", &hybrid_migrated_sealed_rows),
        (
            "hybrid migrated checkpointed compact",
            &hybrid_migrated_checkpointed_sealed_rows,
        ),
    ] {
        if rows["observations"].as_u64() != Some(profile.observations as u64) {
            blockers.push(format!(
                "{engine} sealed observation count is {}; expected {}",
                rows["observations"], profile.observations
            ));
        }
        if rows["receipts"].as_u64() != Some(batches as u64) {
            blockers.push(format!(
                "{engine} sealed receipt count is {}; expected {batches}",
                rows["receipts"]
            ));
        }
    }

    let rollout = rollback_check(
        &default_snapshot,
        &work.join("rollback"),
        &default_roster_digest,
    );
    if rollout["restored_default_validated"] != true
        || rollout["hybrid_objects_absent"] != true
        || rollout["roster_digest_matches_default"] != true
        || rollout["observations"].as_u64() != Some(profile.observations as u64)
        || rollout["receipts"].as_u64() != Some(batches as u64)
    {
        blockers.push(format!("hybrid rollback check failed: {rollout}"));
    }

    let v1_storage = snapshot_file_inventory(&v1_snapshot);
    let default_storage = snapshot_file_inventory(&default_snapshot);
    let hybrid_storage = snapshot_file_inventory(&hybrid_snapshot);
    let hybrid_migrated_storage = snapshot_file_inventory(&hybrid_migrated_snapshot);
    let hybrid_migrated_checkpointed_storage =
        snapshot_file_inventory(&hybrid_migrated_checkpointed_snapshot);
    let v1_wal_frames = wal_frame_count(&v1_storage, page_size);
    let default_wal_frames = wal_frame_count(&default_storage, page_size);
    let hybrid_wal_frames = wal_frame_count(&hybrid_storage, page_size);
    let hybrid_migrated_wal_frames = wal_frame_count(&hybrid_migrated_storage, page_size);
    let hybrid_migrated_checkpointed_wal_frames =
        checkpointed_wal_frame_count(&hybrid_migrated_checkpointed_storage, page_size);
    let default_comparison = compare_storage(&v1_storage, &default_storage);
    let hybrid_comparison = compare_storage(&v1_storage, &hybrid_storage);
    let hybrid_migrated_comparison = compare_storage(&v1_storage, &hybrid_migrated_storage);
    let hybrid_migrated_checkpointed_comparison =
        compare_storage(&v1_storage, &hybrid_migrated_checkpointed_storage);
    let target_raw_ceiling_bytes = v1_storage["logical_bytes"]
        .as_u64()
        .and_then(maximum_bytes_for_strict_40_percent_reduction);
    let target_raw_headroom_bytes = target_raw_ceiling_bytes
        .zip(hybrid_storage["logical_bytes"].as_u64())
        .map(|(ceiling, candidate)| i128::from(ceiling) - i128::from(candidate));
    let target_allocated_ceiling_bytes = v1_storage["allocated_bytes"]
        .as_u64()
        .and_then(maximum_bytes_for_strict_40_percent_reduction);
    let target_allocated_headroom_bytes = target_allocated_ceiling_bytes
        .zip(hybrid_storage["allocated_bytes"].as_u64())
        .map(|(ceiling, candidate)| i128::from(ceiling) - i128::from(candidate));
    let default_raw_target_met = v1_storage["logical_bytes"]
        .as_u64()
        .zip(default_storage["logical_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let default_allocated_target_met = v1_storage["allocated_bytes"]
        .as_u64()
        .zip(default_storage["allocated_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let default_target_met = default_raw_target_met && default_allocated_target_met;
    let hybrid_raw_target_met = v1_storage["logical_bytes"]
        .as_u64()
        .zip(hybrid_storage["logical_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let hybrid_allocated_target_met = v1_storage["allocated_bytes"]
        .as_u64()
        .zip(hybrid_storage["allocated_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let hybrid_target_met = hybrid_raw_target_met && hybrid_allocated_target_met;
    let hybrid_migrated_raw_target_met = v1_storage["logical_bytes"]
        .as_u64()
        .zip(hybrid_migrated_storage["logical_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let hybrid_migrated_allocated_target_met = v1_storage["allocated_bytes"]
        .as_u64()
        .zip(hybrid_migrated_storage["allocated_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let hybrid_migrated_target_met =
        hybrid_migrated_raw_target_met && hybrid_migrated_allocated_target_met;
    let hybrid_migrated_checkpointed_raw_target_met = v1_storage["logical_bytes"]
        .as_u64()
        .zip(hybrid_migrated_checkpointed_storage["logical_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let hybrid_migrated_checkpointed_allocated_target_met = v1_storage["allocated_bytes"]
        .as_u64()
        .zip(hybrid_migrated_checkpointed_storage["allocated_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let hybrid_migrated_checkpointed_target_met = hybrid_migrated_checkpointed_raw_target_met
        && hybrid_migrated_checkpointed_allocated_target_met;
    if !hybrid_migrated_checkpointed_raw_target_met {
        checkpoint_experiment_blockers.push(format!(
            "checkpointed conversion raw DB/WAL/SHM reduction did not strictly exceed 40%: {} basis points",
            hybrid_migrated_checkpointed_comparison["logical_savings_basis_points"]
        ));
    }
    if !hybrid_migrated_checkpointed_allocated_target_met {
        checkpoint_experiment_blockers.push(format!(
            "checkpointed conversion allocated DB/WAL/SHM reduction did not strictly exceed 40%: {} basis points",
            hybrid_migrated_checkpointed_comparison["allocated_savings_basis_points"]
        ));
    }
    if !hybrid_raw_target_met {
        blockers.push(format!(
            "fresh hybrid raw DB/WAL/SHM reduction must strictly exceed 40%: {} basis points",
            hybrid_comparison["logical_savings_basis_points"]
        ));
    }
    if !hybrid_allocated_target_met {
        blockers.push(format!(
            "fresh hybrid allocated DB/WAL/SHM reduction must strictly exceed 40%: {} basis points",
            hybrid_comparison["allocated_savings_basis_points"]
        ));
    }
    if !hybrid_migrated_raw_target_met {
        blockers.push(format!(
            "post-admission hybrid conversion raw DB/WAL/SHM reduction must strictly exceed 40%: {} basis points",
            hybrid_migrated_comparison["logical_savings_basis_points"]
        ));
    }
    if !hybrid_migrated_allocated_target_met {
        blockers.push(format!(
            "post-admission hybrid conversion allocated DB/WAL/SHM reduction must strictly exceed 40%: {} basis points",
            hybrid_migrated_comparison["allocated_savings_basis_points"]
        ));
    }
    if !hybrid_migrated_target_met {
        blockers.push("post-admission hybrid conversion retains WAL frames already emitted for the default full-order index; without a checkpoint/rebuild strategy the converted history fails the >40% raw/allocated gate and migration storage behavior is unqualified".to_owned());
    }
    if !default_target_met {
        blockers.push(format!(
            "production default compact still fails the strict >40% raw/allocated gate: raw={} basis points allocated={} basis points",
            default_comparison["logical_savings_basis_points"],
            default_comparison["allocated_savings_basis_points"]
        ));
    }

    let default_matched = default_read_equivalence["all_surfaces_matched"] == true;
    let hybrid_matched = hybrid_read_equivalence["all_surfaces_matched"] == true;
    let hybrid_migrated_matched = hybrid_migrated_read_equivalence["all_surfaces_matched"] == true;
    let default_complete = default_read_equivalence["all_surfaces_complete"] == true;
    let hybrid_complete = hybrid_read_equivalence["all_surfaces_complete"] == true;
    let hybrid_migrated_complete =
        hybrid_migrated_read_equivalence["all_surfaces_complete"] == true;
    let hybrid_migrated_checkpointed_matched =
        hybrid_migrated_checkpointed_read_equivalence["all_surfaces_matched"] == true;
    let hybrid_migrated_checkpointed_complete =
        hybrid_migrated_checkpointed_read_equivalence["all_surfaces_complete"] == true;
    let fixture_contract_matched = expected_projection
        .iter()
        .all(|projection| projection["matched"] == true)
        && fixture_logical_digest_matched;
    blockers.push("C10 production Store::open, migration, admission and reader dispatch integration is not implemented (F04/H01); this hybrid configuration is test-only".to_owned());
    blockers.push("H02 distinct baseline/candidate release builds, native arm64 workloads, collector opt-in switch and production rollback procedure are pending".to_owned());
    blockers.push("C10 four-repeat performance gate evidence is measured separately by benchmark_million_observation_roster and is not accepted by scripts/storage_v2_compact_gate.py for a diagnostic-only hybrid schema".to_owned());
    blockers.push("the test-only hybrid schema, trigger and thread-local reader guard deliberately fail normal CompactStore shape validation; checkpoint parity uses a narrow cfg(test) format-marker/object preflight, not production shape validation".to_owned());
    blockers.push("C10 repeated production default-profile performance runs and orchestrator integration evidence remain pending".to_owned());

    let storage_and_parity_clear = hybrid_target_met && hybrid_matched && fixture_contract_matched;
    let promotion_recommendation = if !storage_and_parity_clear {
        "DO_NOT_PROMOTE: measured fresh hybrid storage or parity gate failed on this profile"
            .to_owned()
    } else if !hybrid_migrated_target_met {
        format!(
            "DO_NOT_PROMOTE_YET: fresh hybrid admission clears the measured >40% raw/allocated storage and exact-parity gates for {} (raw={} bp, allocated={} bp), but converting the same full default compact history after admission retains full-order WAL frames and fails >40% (raw={} bp, allocated={} bp); production migration/checkpoint behavior, F04/H01/H02 integration, C09 resolution, applicable performance qualification and owner decision remain before promotion",
            profile.name,
            hybrid_comparison["logical_savings_basis_points"],
            hybrid_comparison["allocated_savings_basis_points"],
            hybrid_migrated_comparison["logical_savings_basis_points"],
            hybrid_migrated_comparison["allocated_savings_basis_points"]
        )
    } else {
        format!(
            "DO_NOT_PROMOTE_YET: hybrid clears the measured >40% raw/allocated storage and exact-parity gates for {} (raw={} bp, allocated={} bp), but remains test-only pending F04/H01/H02 production integration, reusable migration/rollback/fault coverage, C09 gate resolution, applicable performance qualification and owner promotion decision",
            profile.name,
            hybrid_comparison["logical_savings_basis_points"],
            hybrid_comparison["allocated_savings_basis_points"]
        )
    };

    let unsupported = if profile.mode == "tool-heavy" {
        vec!["native usage facts are absent from this workload"]
    } else {
        vec!["tool lifecycle facts are absent from this workload"]
    };
    let wal_checkpoint_experiment = json!({
        "diagnostic_only_not_part_of_c10_owner_gate": true,
        "uncheckpointed_conversion_control": "hybrid_migrated_compact",
        "checkpointed_arm": "hybrid_migrated_checkpointed_compact",
        "uses_second_disposable_copy_of_same_sealed_default_snapshot": true,
        "checkpoint_connection_count_for_target": 1,
        "prepared_conversion_statements_closed_before_checkpoint": true,
        "checkpoint": wal_checkpoint,
        "strict_tuple_requirement": { "busy": 0, "log": 0, "checkpointed": 0 },
        "pre_migration_default_validated_open": true,
        "pre_migration_inventory": checkpointed_pre_migration_inventory,
        "pre_migration_roster_digest": checkpointed_pre_migration_roster_digest,
        "pre_migration_roster_matches_untouched_default": checkpointed_pre_migration_roster_matched,
        "post_conversion_pre_checkpoint_inventory": checkpointed_conversion_inventory,
        "post_checkpoint_inventory": checkpointed_inventory,
        "post_checkpoint_typed_reopen_through_cfg_test_seam": true,
        "post_checkpoint_reopen_limitation": "the production CompactStore exact-shape validator still rejects the deliberate C10 test schema; this cfg(test) seam checks format markers and expected C10 object names only",
        "post_checkpoint_roster_digest": checkpointed_roster_digest,
        "post_checkpoint_roster_matches_untouched_default": checkpointed_roster_matches_default,
        "sqlite_integrity_and_object_checks": checkpointed_sqlite_checks,
        "c07_c08_c09_read_equivalence": hybrid_migrated_checkpointed_read_equivalence,
        "storage": {
            "same_v1_reference": true,
            "raw_target_met": hybrid_migrated_checkpointed_raw_target_met,
            "allocated_target_met": hybrid_migrated_checkpointed_allocated_target_met,
            "target_met": hybrid_migrated_checkpointed_target_met,
            "comparison": hybrid_migrated_checkpointed_comparison,
            "raw_and_allocated_inventory": hybrid_migrated_checkpointed_storage,
            "wal_frames": hybrid_migrated_checkpointed_wal_frames,
        },
        "passed": checkpoint_experiment_blockers.is_empty(),
        "blockers": checkpoint_experiment_blockers,
    });

    json!({
        "schema": HYBRID_EVALUATION_SCHEMA,
        "profile": profile.name,
        "status": "hybrid_evaluation_measurement_only",
        "qualification_claim": "none; isolated opt-in hybrid session-index evaluation only; not production schema, migration, or Store dispatch",
        "owner_decision": OWNER_DECISION,
        "producer": {
            "contract": "scripts/storage_v2/source.py",
            "expected_projection_contract": "scripts/storage_v2/expected.py:adapter_facts",
            "mode": profile.mode,
            "seed": A01_SEED,
            "source_ids": A01_SOURCE_IDS,
            "producer_records": profile.observations,
            "records_per_source": profile.per_source(),
            "maximum_batch_records": A01_POLL_RECORDS,
            "sessions": profile.sessions,
            "batches": batches,
        },
        "measurement_conditions": runtime_conditions(
            profile,
            batches,
            &actual_fixture_logical_sha256,
            fixture_logical_digest_matched,
        ),
        "fixture_logical_sha256": actual_fixture_logical_sha256,
        "fixture_logical_digest_matched": fixture_logical_digest_matched,
        "fixture_digests": expected_projection
            .iter()
            .map(|projection| {
                json!({
                    "source_id": projection["source_id"],
                    "logical_sha256": projection["actual"]["logical_sha256"],
                    "rows": projection["actual"]["rows"],
                    "by_kind": projection["actual"]["by_kind"],
                    "matched": projection["matched"],
                })
            })
            .collect::<Vec<_>>(),
        "candidate_admission_order": admission_order.label(),
        "page_size_bytes": page_size,
        "page_size_sensitivity_diagnostic_only": page_size_diagnostic_only,
        "admission": {
            "matched_batch_digest_inputs": true,
            "v1_default_hybrid_inserted_rows": admitted_observations,
            "retention_actions": 0,
            "retention_state_equivalent": v1_inventory["retention_state"] == default_inventory["retention_state"]
                && v1_inventory["retention_state"] == hybrid_inventory["retention_state"]
                && v1_inventory["retention_state"] == hybrid_migrated_inventory["retention_state"]
                && v1_inventory["retention_state"] == hybrid_migrated_checkpointed_inventory["retention_state"],
            "default_and_fresh_hybrid_receive_identical_a01_batches": true,
        },
        "engines": {
            "legacy_indexed_v1": {
                "inventory": v1_inventory,
                "sealed_query_row_counts": v1_sealed_rows,
                "storage": v1_storage,
                "wal_frames": v1_wal_frames,
            },
            "default_compact": {
                "inventory": default_inventory,
                "sealed_query_row_counts": default_sealed_rows,
                "storage": default_storage,
                "wal_frames": default_wal_frames,
                "session_index_accounting": default_index_accounting,
            },
            "hybrid_compact": {
                "inventory": hybrid_inventory,
                "sealed_query_row_counts": hybrid_sealed_rows,
                "storage": hybrid_storage,
                "wal_frames": hybrid_wal_frames,
                "session_index_accounting": hybrid_index_accounting,
            },
            "hybrid_migrated_compact": {
                "inventory": hybrid_migrated_inventory,
                "sealed_query_row_counts": hybrid_migrated_sealed_rows,
                "storage": hybrid_migrated_storage,
                "wal_frames": hybrid_migrated_wal_frames,
                "session_index_accounting": hybrid_migrated_index_accounting,
            },
            "hybrid_migrated_checkpointed_compact": {
                "inventory": hybrid_migrated_checkpointed_inventory,
                "sealed_query_row_counts": hybrid_migrated_checkpointed_sealed_rows,
                "storage": hybrid_migrated_checkpointed_storage,
                "wal_frames": hybrid_migrated_checkpointed_wal_frames,
                "session_index_accounting": hybrid_migrated_checkpointed_index_accounting,
            },
        },
        "read_equivalence": {
            "default_compact": default_read_equivalence,
            "hybrid_compact": hybrid_read_equivalence,
            "hybrid_migrated_compact": hybrid_migrated_read_equivalence,
            "hybrid_migrated_checkpointed_compact": hybrid_migrated_checkpointed_read_equivalence,
            "all_engines_match": default_matched
                && hybrid_matched
                && hybrid_migrated_matched
                && hybrid_migrated_checkpointed_matched,
            "all_surfaces_complete_default_and_hybrids": default_complete
                && hybrid_complete
                && hybrid_migrated_complete
                && hybrid_migrated_checkpointed_complete,
            "exact_parity_scope": "C07 observation and session-scoped history, C08 roster and C09 usage query matched page equality against indexed legacy V1; completeness reflects bounded production scan limits",
        },
        "standard_usage_diagnostic": {
            "default_compact": standard_usage_diagnostic,
            "hybrid_compact": hybrid_standard_usage_diagnostic,
            "hybrid_migrated_compact": hybrid_migrated_standard_usage_diagnostic,
            "hybrid_migrated_checkpointed_compact": hybrid_migrated_checkpointed_standard_usage_diagnostic,
        },
        "wal_checkpoint_experiment": wal_checkpoint_experiment,
        "migration": {
            "method": "test-only: convert an untouched sealed default compact copy in place; hybrid_migrated_compact is the uncheckpointed control and wal_checkpoint_experiment uses a second disposable default copy",
            "pre_migration_default_validated_open": true,
            "pre_migration_roster_digest_matches_default": pre_migration_roster_digest == default_roster_digest,
            "pre_migration_inventory": pre_migration_inventory,
            "post_migration_hybrid_reopens_through_validated_lifecycle": false,
            "post_migration_hybrid_reopen_limitation": "test-only hybrid schema intentionally fails production candidate shape validation",
            "post_migration_storage_target_met": hybrid_migrated_target_met,
            "inherited_wal_frames_note": "the restored default compact snapshot carries its full-order admission WAL frames; in-place hybrid conversion appends frames rather than removing already-written WAL history",
        },
        "rollback": rollout,
        "fault_recovery": {
            "hybrid_test": "c10_hybrid_admission_failure_rolls_back_and_replay_survives_raw_reopen (injected admission failure rollback, durable replay after raw connection reopen)",
            "candidate_bound_a04": "separate CI workflow_dispatch evidence remains bound to the default compact candidate and does not include the test-only hybrid configuration",
        },
        "storage": {
            "basis": "raw sealed history.sqlite + history.sqlite-wal + history.sqlite-shm (+ any SQLite journal present)",
            "page_size_bytes": page_size,
            "target_reduction_percent": 40,
            "target_requires_strictly_greater_than_40_percent": true,
            "target_reduction_requires_both_raw_and_allocated": true,
            "default_compact": {
                "raw_target_met": default_raw_target_met,
                "allocated_target_met": default_allocated_target_met,
                "target_met": default_target_met,
                "comparison": default_comparison,
            },
            "hybrid_compact": {
                "raw_target_met": hybrid_raw_target_met,
                "allocated_target_met": hybrid_allocated_target_met,
                "target_met": hybrid_target_met,
                "target_raw_ceiling_bytes": target_raw_ceiling_bytes,
                "target_raw_headroom_bytes": target_raw_headroom_bytes,
                "target_allocated_ceiling_bytes": target_allocated_ceiling_bytes,
                "target_allocated_headroom_bytes": target_allocated_headroom_bytes,
                "comparison": hybrid_comparison,
            },
            "hybrid_migrated_compact": {
                "raw_target_met": hybrid_migrated_raw_target_met,
                "allocated_target_met": hybrid_migrated_allocated_target_met,
                "target_met": hybrid_migrated_target_met,
                "comparison": hybrid_migrated_comparison,
            },
            "hybrid_migrated_checkpointed_compact": {
                "raw_target_met": hybrid_migrated_checkpointed_raw_target_met,
                "allocated_target_met": hybrid_migrated_checkpointed_allocated_target_met,
                "target_met": hybrid_migrated_checkpointed_target_met,
                "comparison": hybrid_migrated_checkpointed_comparison,
            },
        },
        "qualified": false,
        "promotion_recommendation": promotion_recommendation,
        "qualification_gates": {
            "hybrid_raw_storage_over_40_percent": hybrid_raw_target_met,
            "hybrid_allocated_storage_over_40_percent": hybrid_allocated_target_met,
            "hybrid_exact_read_parity": hybrid_matched,
            "hybrid_migrated_raw_storage_over_40_percent": hybrid_migrated_raw_target_met,
            "hybrid_migrated_allocated_storage_over_40_percent": hybrid_migrated_allocated_target_met,
            "hybrid_migrated_exact_read_parity": hybrid_migrated_matched,
            "default_compact_storage_over_40_percent": default_target_met,
            "default_compact_exact_read_parity": default_matched,
            "production_schema_and_store_dispatch_integrated": false,
            "reusable_migration_and_rollback_in_production_path": false,
            "hybrid_candidate_bound_a04_fault_recovery": false,
            "production_performance_gate": false,
            "h02_native_arm64_evidence": false,
            "qualification_complete": false,
        },
        "blockers": blockers,
        "expected_projection": expected_projection,
        "workload_not_exercised": unsupported,
    })
}

fn audit_engine_inventory(
    engine: &str,
    inventory: &Value,
    profile: Profile,
    batches: usize,
    blockers: &mut Vec<String>,
) {
    if inventory["retention_state"] != json!([[1, 0, 0, 0]]) {
        blockers.push(format!(
            "{engine} retention state changed from the neutral initial state: {}",
            inventory["retention_state"]
        ));
    }
    if inventory["journal_mode"] != "wal"
        || inventory["synchronous"] != 2
        || inventory["wal_autocheckpoint"] != 0
    {
        blockers.push(format!(
            "{engine} journal controls differ from WAL/FULL/autocheckpoint=0: {}",
            json!({
                "journal_mode": inventory["journal_mode"],
                "synchronous": inventory["synchronous"],
                "wal_autocheckpoint": inventory["wal_autocheckpoint"],
            })
        ));
    }
    for (table, expected_rows) in [
        ("agenturm_observations", profile.observations),
        ("agenturm_ingest_receipts", batches),
        ("agenturm_history_batches", batches),
        ("agenturm_source_state", A01_SOURCE_IDS.len()),
        ("agenturm_session_summaries", profile.sessions),
        ("agenturm_retention_state", 1),
    ] {
        let rows = inventory["tables"][table].as_u64();
        if rows != Some(expected_rows as u64) {
            blockers.push(format!(
                "{engine} table {table} has {rows:?} rows; expected {expected_rows}"
            ));
        }
    }
}

fn restore_sealed_files(snapshot: &Path, destination: &Path) -> PathBuf {
    create_private_dir(destination);
    let database = destination.join("history.sqlite");
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let source = snapshot.join(format!("history.sqlite{suffix}"));
        if source.exists() {
            fs::copy(&source, destination.join(format!("history.sqlite{suffix}"))).unwrap_or_else(
                |error| {
                    panic!(
                        "copy sealed file {} to {}: {error}",
                        source.display(),
                        destination.display()
                    )
                },
            );
        }
    }
    database
}

fn checkpointed_wal_frame_count(storage: &Value, page_size: u32) -> u64 {
    if storage["files"]["history.sqlite-wal"]["logical_bytes"].as_u64() == Some(0) {
        0
    } else {
        wal_frame_count(storage, page_size)
    }
}

fn wal_checkpoint_truncate(connection: &Connection) -> Value {
    match connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    }) {
        Ok((busy, log, checkpointed)) => json!({
            "mode": "TRUNCATE",
            "busy": busy,
            "log": log,
            "checkpointed": checkpointed,
            "strictly_validated": busy == 0 && log == 0 && checkpointed == 0,
            "expected": { "busy": 0, "log": 0, "checkpointed": 0 },
        }),
        Err(error) => json!({
            "mode": "TRUNCATE",
            "busy": null,
            "log": null,
            "checkpointed": null,
            "strictly_validated": false,
            "expected": { "busy": 0, "log": 0, "checkpointed": 0 },
            "error": error.to_string(),
        }),
    }
}

fn check_hybrid_sqlite_integrity(connection: &Connection) -> Value {
    let integrity = {
        let mut statement = connection
            .prepare("PRAGMA integrity_check")
            .expect("prepare checkpointed SQLite integrity check");
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query checkpointed SQLite integrity check")
            .map(|row| row.expect("read checkpointed SQLite integrity result"))
            .collect::<Vec<_>>()
    };
    let foreign_key_violations = {
        let mut statement = connection
            .prepare("PRAGMA foreign_key_check")
            .expect("prepare checkpointed SQLite foreign-key check");
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .expect("query checkpointed SQLite foreign-key check")
            .map(|row| row.expect("read checkpointed SQLite foreign-key violation"))
            .collect::<Vec<_>>()
    };
    let actual_hybrid_objects = {
        let mut statement = connection
            .prepare(
                "SELECT type, name FROM sqlite_schema
                 WHERE name LIKE 'agenturm_c10_%'
                    OR name = 'agenturm_observations_by_dense_session'
                 ORDER BY type, name",
            )
            .expect("prepare checkpointed C10 object inventory");
        statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("query checkpointed C10 object inventory")
            .map(|row| row.expect("read checkpointed C10 object"))
            .collect::<Vec<_>>()
    };
    let expected_hybrid_objects = vec![
        (
            "index".to_owned(),
            "agenturm_observations_by_dense_session".to_owned(),
        ),
        (
            "table".to_owned(),
            "agenturm_c10_dense_session_groups".to_owned(),
        ),
        (
            "trigger".to_owned(),
            "agenturm_c10_test_promote_dense_session_groups".to_owned(),
        ),
    ];
    let promoted_column_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('agenturm_observations')
             WHERE name = 'c10_test_order_promoted'",
            [],
            |row| row.get(0),
        )
        .expect("inspect checkpointed C10 promoted column");
    let objects_matched =
        actual_hybrid_objects == expected_hybrid_objects && promoted_column_count == 1;
    let passed =
        integrity.as_slice() == ["ok"] && foreign_key_violations.is_empty() && objects_matched;
    json!({
        "passed": passed,
        "integrity_check": integrity,
        "foreign_key_violations": foreign_key_violations,
        "hybrid_objects": actual_hybrid_objects,
        "expected_hybrid_objects": expected_hybrid_objects,
        "promoted_column_count": promoted_column_count,
        "objects_matched": objects_matched,
    })
}

fn rollback_check(default_snapshot: &Path, work: &Path, expected_roster_digest: &str) -> Value {
    let path = restore_sealed_files(default_snapshot, work);
    let restored = SyntheticCandidateFixture::open_existing_disk(&path).expect(
        "restored pre-migration files must reopen through validated default compact lifecycle",
    );
    let connection = restored.diagnostic_connection();
    let hybrid_objects: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE name IN (
                 'agenturm_c10_dense_session_groups',
                 'agenturm_observations_by_dense_session',
                 'agenturm_c10_test_promote_dense_session_groups'
             ) OR name LIKE 'agenturm_c10_%'",
            [],
            |row| row.get(0),
        )
        .expect("count hybrid objects in restored default compact");
    let promoted_column: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('agenturm_observations')
             WHERE name = 'c10_test_order_promoted'",
            [],
            |row| row.get(0),
        )
        .expect("inspect restored default compact observation columns");
    let observations = table_rows(connection, "agenturm_observations");
    let receipts = table_rows(connection, "agenturm_ingest_receipts");
    let roster_digest = value_sha256(
        &restored
            .query_sessions(&SessionQuery::latest(256))
            .expect("query restored default compact roster"),
    );
    drop(restored);
    let _ = fs::remove_dir_all(work);
    json!({
        "restored_default_validated": true,
        "hybrid_objects_absent": hybrid_objects == 0 && promoted_column == 0,
        "roster_digest_matches_default": roster_digest == expected_roster_digest,
        "roster_logical_sha256": roster_digest,
        "observations": observations,
        "receipts": receipts,
        "method": "restore sealed pre-migration default DB/WAL/SHM copy and reopen through validated default compact lifecycle",
    })
}

fn write_hybrid_report(output_root: &Path, profiles: &[Value]) {
    let report = json!({
        "schema": HYBRID_EVALUATION_SCHEMA,
        "qualification": "isolated opt-in measurement only; test-only hybrid session index is not production schema, migration, or Store dispatch",
        "owner_decision": OWNER_DECISION,
        "overall_status": "hybrid_evaluation_measurement_only",
        "qualified": false,
        "seed": A01_SEED,
        "profiles": profiles,
        "unsupported": [
            "A01 large, telemetry-heavy, payload-heavy, and long-id workloads",
            "OTLP ingestion, telemetry payloads, linked traces, host inventory, retention pruning, and production migration",
            "production runtime collection/decoder path; batches come from the checked-in A01 source.py framed producer and are admitted directly to all three stores",
            "production Store::open/open_read_only/open_collector dispatch, collector opt-in switch, and durable schema promotion"
        ],
    });
    write_json_atomic(&output_root.join("report.json"), &report);
}

fn hybrid_fault_batch(
    request_id: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    event_id: &str,
    observed_at_unix_ns: u64,
) -> ObservationBatch {
    let mut batch = ObservationBatch::new_deterministic(
        "harness.fixture",
        expected_cursor.map(str::to_owned),
        next_cursor,
        vec![StoredObservation {
            event_id: event_id.to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-hybrid-fault".to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns,
            kind: ObservationKind::Activity {
                category: "hybrid-fault".to_owned(),
            },
        }],
    )
    .expect("valid hybrid fault-recovery batch");
    batch.request_id = request_id.to_owned();
    batch
}

#[test]
fn c10_hybrid_admission_failure_rolls_back_and_replay_survives_raw_reopen() {
    let root = temp_directory();
    let path = root.join("hybrid-fault.sqlite");
    let mut store = CompactStore::create_new_disk(&path).expect("create disk compact store");
    store
        .configure_hybrid_session_index_for_test()
        .expect("configure hybrid session index for fault test");
    let seed = hybrid_fault_batch("hybrid-fault-seed", None, "cursor-1", "event-1", 1);
    assert!(matches!(
        store.admit_batch(&seed).expect("admit seed batch"),
        AdmissionOutcome::Committed { inserted: 1, .. }
    ));
    let update = hybrid_fault_batch(
        "hybrid-fault-update",
        Some("cursor-1"),
        "cursor-2",
        "event-2",
        2,
    );
    {
        let fault = crate::v2_admission::test_faults::with_faults(
            crate::v2_admission::test_faults::FaultAction::Fail,
            crate::v2_admission::test_faults::FaultAction::None,
        );
        let failed = store.admit_batch(&update);
        drop(fault);
        assert!(failed.is_err(), "injected admission failure must fail");
    }
    {
        let connection = store.diagnostic_connection();
        assert_eq!(table_rows(connection, "agenturm_observations"), 1);
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM agenturm_ingest_receipts WHERE request_id = 'hybrid-fault-update'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("count failed update receipt"),
            0
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT cursor FROM agenturm_source_state WHERE source_id = 'harness.fixture'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .expect("read source cursor after rollback"),
            "cursor-1"
        );
    }
    assert!(matches!(
        store.admit_batch(&update).expect("retry after rollback"),
        AdmissionOutcome::Committed { inserted: 1, .. }
    ));
    drop(store);

    let mut connection = Connection::open(&path).expect("raw reopen hybrid database after crash");
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .expect("enable raw reopen WAL");
    connection
        .pragma_update(None, "synchronous", "FULL")
        .expect("enable raw reopen synchronous FULL");
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .expect("enable raw reopen foreign keys");
    assert!(matches!(
        crate::v2_admission::admit_compact_batch(&mut connection, &update)
            .expect("replay committed update after raw reopen"),
        AdmissionOutcome::Replay { .. }
    ));
    assert_eq!(table_rows(&connection, "agenturm_observations"), 2);
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM agenturm_ingest_receipts WHERE request_id = 'hybrid-fault-update'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("count durable update receipt"),
        1
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT cursor FROM agenturm_source_state WHERE source_id = 'harness.fixture'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("read durable source cursor"),
        "cursor-2"
    );
    drop(connection);
    let _ = fs::remove_dir_all(&root);
}
