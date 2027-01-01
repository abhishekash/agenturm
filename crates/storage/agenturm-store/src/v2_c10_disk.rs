//! Explicit disk-backed C10 qualification runner.
//!
//! This ignored test drives the checked-in A01 `source.py` framed producer,
//! admits each exact batch into a writable V1 store and the compact candidate,
//! verifies the supported C07/C08/C09 read surfaces, then seals raw SQLite
//! database/WAL/SHM copies and live row inventories for profiling. It is not a
//! production dispatch path, and it does not claim coverage for A01 workloads
//! that the compact candidate does not yet support.

use super::{CandidateError, InitializationStage, SyntheticCandidateFixture};
#[path = "v2_c10_hybrid.rs"]
mod hybrid_evaluation;
use crate::replay_index;
use crate::v2_indexes;
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CommitOutcome, CompactCapability, CompactStore, EvidenceOwner, EvidenceRecord,
    ObservationBatch, ObservationIdentity, ObservationKind, SessionQuery, Store, StoreError,
    StoredObservation, StoredScope, TelemetryBinding, TelemetryLogTextBinding, TelemetryPayload,
    TelemetryPayloadRecord,
};
use agenturm_kernel::ExtensionId;
use agenturm_kernel::retained_history::UsageHistoryQuery;
use agenturm_kernel::{ObservationPage, ObservationQuery};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const A01_SEED: u32 = 35_035;
const A01_SOURCE_IDS: [&str; 2] = ["fixture.storage-a", "fixture.storage-b"];
const A01_FRAME_BYTES: usize = 64 * 1024;
const A01_POLL_RECORDS: usize = 256;
const HISTORY_PAGE_SIZE: usize = 2_048;
const USAGE_DAY_NS: u64 = 86_400_000_000_000;
const DEFAULT_SQLITE_PAGE_SIZE: u32 = 4_096;

#[derive(Clone, Copy)]
struct Profile {
    name: &'static str,
    mode: &'static str,
    sessions: usize,
    observations: usize,
}

impl Profile {
    const fn per_source(self) -> usize {
        self.observations / A01_SOURCE_IDS.len()
    }

    fn source_sessions(self) -> usize {
        self.sessions / A01_SOURCE_IDS.len()
    }
}

#[derive(Clone, Copy)]
enum AdmissionOrder {
    ProducerBatch,
    SessionIndexLocality,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionIndexPath {
    FullOrder,
    HybridPromoted,
    NarrowTimeOnly,
}

impl SessionIndexPath {
    fn from_environment() -> Self {
        match std::env::var("AGENTURM_C10_SESSION_INDEX_PATH") {
            Ok(path) => Self::parse(Some(&path)),
            Err(std::env::VarError::NotPresent) => Self::parse(None),
            Err(std::env::VarError::NotUnicode(_)) => {
                panic!(
                    "AGENTURM_C10_SESSION_INDEX_PATH must be full-order, hybrid-promoted, or narrow-time-only"
                )
            }
        }
    }

    fn parse(path: Option<&str>) -> Self {
        match path {
            None | Some("full-order") => Self::FullOrder,
            Some("hybrid-promoted") => Self::HybridPromoted,
            Some("narrow-time-only") => Self::NarrowTimeOnly,
            Some(_) => {
                panic!(
                    "AGENTURM_C10_SESSION_INDEX_PATH must be full-order, hybrid-promoted, or narrow-time-only"
                )
            }
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::FullOrder => "full-order",
            Self::HybridPromoted => "hybrid-promoted",
            Self::NarrowTimeOnly => "narrow-time-only",
        }
    }
}

#[test]
fn c10_session_index_paths_keep_diagnostics_independent_and_default_wide() {
    assert_eq!(SessionIndexPath::parse(None), SessionIndexPath::FullOrder);
    assert_eq!(
        SessionIndexPath::parse(Some("full-order")),
        SessionIndexPath::FullOrder
    );
    assert_eq!(
        SessionIndexPath::parse(Some("narrow-time-only")),
        SessionIndexPath::NarrowTimeOnly
    );
    assert_eq!(
        SessionIndexPath::parse(Some("hybrid-promoted")),
        SessionIndexPath::HybridPromoted
    );
}

impl AdmissionOrder {
    fn from_environment() -> Self {
        match std::env::var("AGENTURM_C10_ADMISSION_ORDER") {
            Ok(order) if order == "producer-batch" => Self::ProducerBatch,
            Ok(order) if order == "session-index-locality" => Self::SessionIndexLocality,
            Err(std::env::VarError::NotPresent) => Self::ProducerBatch,
            Ok(_) | Err(std::env::VarError::NotUnicode(_)) => {
                panic!(
                    "AGENTURM_C10_ADMISSION_ORDER must be producer-batch or session-index-locality"
                )
            }
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::ProducerBatch => "producer-batch",
            Self::SessionIndexLocality => "session-index-locality",
        }
    }
}

// Canonical full A01 contracts (not their smoke subsets).
const PROFILES: [Profile; 2] = [
    Profile {
        name: "standard",
        mode: "usage",
        sessions: 200,
        observations: 20_000,
    },
    Profile {
        name: "tool-heavy",
        mode: "tool-heavy",
        sessions: 200,
        observations: 20_000,
    },
];

#[test]
#[ignore = "disk qualification writes retained synthetic DB/WAL/SHM evidence; set AGENTURM_C10_OUTPUT_DIR"]
fn c10_disk_qualification_runner() {
    let page_size = page_size_from_environment();
    let page_size_diagnostic_only = page_size != DEFAULT_SQLITE_PAGE_SIZE
        || std::env::var_os("AGENTURM_C10_PAGE_SIZE_BYTES").is_some();
    let output_root = reserve_output_root();
    let admission_order = AdmissionOrder::from_environment();
    let session_index_path = SessionIndexPath::from_environment();
    let work_root = output_root.join(".working");
    create_private_dir(&work_root);
    let mut profile_reports = Vec::new();

    for profile in PROFILES {
        let evidence = qualify_profile(
            &output_root,
            &work_root,
            profile,
            page_size,
            page_size_diagnostic_only,
            admission_order,
            session_index_path,
        );
        profile_reports.push(evidence);
        write_report(&output_root, &profile_reports);
    }

    write_report(&output_root, &profile_reports);
    fs::remove_dir_all(&work_root)
        .expect("remove task-owned working databases after sealing snapshots");
    println!(
        "C10 disk qualification evidence: {}",
        output_root.join("report.json").display()
    );
}

fn page_size_from_environment() -> u32 {
    match std::env::var("AGENTURM_C10_PAGE_SIZE_BYTES") {
        Err(std::env::VarError::NotPresent) => DEFAULT_SQLITE_PAGE_SIZE,
        Ok(value) if value == "1024" => 1_024,
        Ok(value) if value == "2048" => 2_048,
        Ok(value) if value == "4096" => 4_096,
        Ok(_) | Err(std::env::VarError::NotUnicode(_)) => {
            panic!("AGENTURM_C10_PAGE_SIZE_BYTES must be one of 1024, 2048, or 4096")
        }
    }
}

fn reserve_output_root() -> PathBuf {
    let configured = std::env::var_os("AGENTURM_C10_OUTPUT_DIR")
        .expect("set AGENTURM_C10_OUTPUT_DIR to a new, empty destination outside HOME");
    let requested = PathBuf::from(configured);
    assert!(
        requested.is_absolute(),
        "qualification destination must be absolute"
    );
    assert!(
        !requested
            .components()
            .any(|component| component == Component::ParentDir),
        "qualification destination must not contain '..'"
    );
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|path| fs::canonicalize(path).ok());
    #[cfg(unix)]
    let (operator_uid, operator_gid) = home
        .as_ref()
        .and_then(|path| fs::metadata(path).ok())
        .map(|metadata| {
            use std::os::unix::fs::MetadataExt;
            (metadata.uid(), metadata.gid())
        })
        .expect("read operator HOME ownership for destination safety");
    #[cfg(unix)]
    validate_destination_ancestors(&requested, operator_uid, operator_gid);
    #[cfg(not(unix))]
    validate_destination_ancestors(&requested);
    if let Some(home) = home {
        assert!(
            !requested.starts_with(home),
            "qualification destination must be outside operator HOME"
        );
    }
    assert!(
        fs::symlink_metadata(&requested).is_err(),
        "refusing existing qualification destination {}",
        requested.display()
    );

    create_private_dir(&requested);
    requested
}

#[cfg(unix)]
fn validate_destination_ancestors(requested: &Path, operator_uid: u32, operator_gid: u32) {
    let mut current = PathBuf::new();
    let components: Vec<_> = requested.components().collect();
    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        if index + 1 == components.len() {
            break;
        }
        let metadata = fs::symlink_metadata(&current).unwrap_or_else(|error| {
            panic!(
                "invalid destination ancestor {}: {error}",
                current.display()
            )
        });
        assert!(
            !metadata.file_type().is_symlink() && metadata.is_dir(),
            "qualification path ancestors must be real directories: {}",
            current.display()
        );
        use std::os::unix::fs::MetadataExt;
        let mode = metadata.mode();
        let trusted_operator_group =
            mode & 0o002 == 0 && mode & 0o020 != 0 && metadata.gid() == operator_gid;
        assert!(
            mode & 0o022 == 0
                || mode & 0o1000 != 0
                || (metadata.uid() == operator_uid && trusted_operator_group),
            "refusing group/world-writable non-sticky ancestor {}",
            current.display()
        );
    }
}

#[cfg(not(unix))]
fn validate_destination_ancestors(requested: &Path) {
    let mut current = PathBuf::new();
    let components: Vec<_> = requested.components().collect();
    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        if index + 1 == components.len() {
            break;
        }
        let metadata = fs::symlink_metadata(&current).unwrap_or_else(|error| {
            panic!(
                "invalid destination ancestor {}: {error}",
                current.display()
            )
        });
        assert!(
            !metadata.file_type().is_symlink() && metadata.is_dir(),
            "qualification path ancestors must be real directories: {}",
            current.display()
        );
    }
}

fn create_private_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(path)
            .unwrap_or_else(|error| panic!("create new directory {}: {error}", path.display()));
    }
    #[cfg(not(unix))]
    fs::create_dir(path)
        .unwrap_or_else(|error| panic!("create new directory {}: {error}", path.display()));
}

fn qualify_profile(
    output_root: &Path,
    work_root: &Path,
    profile: Profile,
    page_size: u32,
    page_size_diagnostic_only: bool,
    admission_order: AdmissionOrder,
    session_index_path: SessionIndexPath,
) -> Value {
    let work = work_root.join(profile.name);
    let v1_work = work.join("v1");
    let compact_work = work.join("compact");
    create_private_dir(&work);
    create_private_dir(&v1_work);
    create_private_dir(&compact_work);
    let v1_path = v1_work.join("history.sqlite");
    let compact_path = compact_work.join("history.sqlite");

    let mut v1 = Store::open_fresh_with_page_size(&v1_path, page_size)
        .expect("open new writable V1 fixture with matched page size");
    let v1_page_size: i64 = pragma(&v1.connection, "page_size");
    assert_eq!(
        v1_page_size,
        i64::from(page_size),
        "V1 page size must be set before schema initialization"
    );
    v1.connection
        .pragma_update(None, "wal_autocheckpoint", 0)
        .expect("disable V1 automatic WAL checkpoint");
    let checkpoint: i64 = v1
        .connection
        .pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))
        .expect("read V1 automatic checkpoint setting");
    assert_eq!(checkpoint, 0);

    let created_compact =
        SyntheticCandidateFixture::create_new_disk_with_page_size(&compact_path, page_size)
            .expect("create disk compact candidate with matched page size");
    drop(created_compact);
    let mut compact = SyntheticCandidateFixture::open_existing_disk(&compact_path)
        .expect("reopen exact compact candidate through its validated lifecycle");
    match session_index_path {
        SessionIndexPath::FullOrder => {}
        SessionIndexPath::HybridPromoted => compact
            .configure_hybrid_session_index_for_test()
            .expect("install test-only hybrid session index"),
        SessionIndexPath::NarrowTimeOnly => compact
            .configure_narrow_session_index_for_test()
            .expect("install diagnostic narrow session index"),
    }
    let _hybrid_query = match session_index_path {
        SessionIndexPath::FullOrder => None,
        SessionIndexPath::HybridPromoted => {
            Some(crate::v2_history::use_hybrid_session_index_for_test())
        }
        SessionIndexPath::NarrowTimeOnly => None,
    };
    let compact_page_size: i64 = pragma(compact.diagnostic_connection(), "page_size");
    assert_eq!(
        compact_page_size,
        i64::from(page_size),
        "compact page size must be set before schema initialization"
    );
    assert_eq!(
        v1_page_size, compact_page_size,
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

            let v1_outcome = v1.commit_batch(&batch).expect("admit A01 batch to V1");
            let compact_outcome = match admission_order {
                AdmissionOrder::ProducerBatch => compact.admit_batch(&batch),
                AdmissionOrder::SessionIndexLocality => {
                    compact.admit_batch_session_locality(&batch)
                }
            }
            .expect("admit identical A01 batch to compact");
            let inserted = match v1_outcome {
                CommitOutcome::Committed { inserted } => inserted,
                CommitOutcome::Replay => panic!("fresh V1 run unexpectedly replayed a batch"),
            };
            assert!(
                matches!(compact_outcome, AdmissionOutcome::Committed { .. }),
                "fresh compact run unexpectedly replayed a batch"
            );
            assert_eq!(compact_outcome.inserted(), inserted);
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
    let compact_inventory = database_inventory(compact.diagnostic_connection());
    for (name, inventory) in [("V1", &v1_inventory), ("compact", &compact_inventory)] {
        if inventory["retention_state"] != json!([[1, 0, 0, 0]]) {
            blockers.push(format!(
                "{name} retention state changed from the neutral initial state: {}",
                inventory["retention_state"]
            ));
        }
        if inventory["journal_mode"] != "wal"
            || inventory["synchronous"] != 2
            || inventory["wal_autocheckpoint"] != 0
        {
            blockers.push(format!(
                "{name} journal controls differ from WAL/FULL/autocheckpoint=0: {}",
                json!({
                    "journal_mode": inventory["journal_mode"],
                    "synchronous": inventory["synchronous"],
                    "wal_autocheckpoint": inventory["wal_autocheckpoint"],
                })
            ));
        }
    }
    if v1_inventory["retention_state"] != compact_inventory["retention_state"] {
        blockers.push("V1 and compact retention states differ".to_owned());
    }
    for (engine, inventory) in [("V1", &v1_inventory), ("compact", &compact_inventory)] {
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

    let v1_snapshot = output_root.join(profile.name).join("v1");
    let compact_snapshot = output_root.join(profile.name).join("compact");
    create_private_dir(&output_root.join(profile.name));
    create_private_dir(&v1_snapshot);
    create_private_dir(&compact_snapshot);
    seal_sqlite_files(&v1_path, &v1_snapshot);
    seal_sqlite_files(&compact_path, &compact_snapshot);

    let history = verify_observation_pages(&v1, &compact, profile.observations);
    let session_history = verify_session_observation_pages(&v1, &compact, profile.observations);
    let sessions = verify_sessions(&v1, &compact, profile.sessions);
    let usage = verify_usage(&v1, &compact, &usage_query);
    let usage_diagnostic = (profile.name == "standard"
        && std::env::var_os("AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC").as_deref()
            == Some(std::ffi::OsStr::new("1")))
    .then(|| measure_standard_usage(&v1, &compact, &usage_query));
    blockers.push("C10 repeated default-profile performance runs are pending".to_owned());
    append_check_blockers("C07 history", &history, &mut blockers);
    append_check_blockers(
        "C07 session-scoped history",
        &session_history,
        &mut blockers,
    );
    append_check_blockers("C08 roster", &sessions, &mut blockers);
    append_check_blockers("C09 usage", &usage, &mut blockers);
    let session_index_accounting =
        session_index_accounting(compact.diagnostic_connection(), session_index_path);

    // Close the live stores before checking that each sealed DB/WAL/SHM set can
    // independently answer a real query. These are byte copies of the live
    // files, not SQLite backups or compact-to-V1 fallbacks.
    drop(compact);
    drop(v1);
    let v1_sealed_rows = verify_sealed_snapshot(&v1_snapshot.join("history.sqlite"));
    let compact_sealed_rows = verify_sealed_snapshot(&compact_snapshot.join("history.sqlite"));
    for (engine, rows) in [("V1", &v1_sealed_rows), ("compact", &compact_sealed_rows)] {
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

    let v1_storage = snapshot_file_inventory(&v1_snapshot);
    let compact_storage = snapshot_file_inventory(&compact_snapshot);
    let v1_wal_frames = wal_frame_count(&v1_storage, page_size);
    let compact_wal_frames = wal_frame_count(&compact_storage, page_size);
    let storage_comparison = compare_storage(&v1_storage, &compact_storage);
    let target_raw_ceiling_bytes = v1_storage["logical_bytes"]
        .as_u64()
        .and_then(maximum_bytes_for_strict_40_percent_reduction);
    let target_raw_headroom_bytes = target_raw_ceiling_bytes
        .zip(compact_storage["logical_bytes"].as_u64())
        .map(|(ceiling, candidate)| i128::from(ceiling) - i128::from(candidate));
    let target_allocated_ceiling_bytes = v1_storage["allocated_bytes"]
        .as_u64()
        .and_then(maximum_bytes_for_strict_40_percent_reduction);
    let target_allocated_headroom_bytes = target_allocated_ceiling_bytes
        .zip(compact_storage["allocated_bytes"].as_u64())
        .map(|(ceiling, candidate)| i128::from(ceiling) - i128::from(candidate));
    let raw_target_met = v1_storage["logical_bytes"]
        .as_u64()
        .zip(compact_storage["logical_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let allocated_target_met = v1_storage["allocated_bytes"]
        .as_u64()
        .zip(compact_storage["allocated_bytes"].as_u64())
        .is_some_and(|(baseline, candidate)| {
            storage_reduction_exceeds_40_percent(baseline, candidate)
        });
    let target_met = raw_target_met && allocated_target_met;
    if !raw_target_met {
        blockers.push(format!(
            "raw DB/WAL/SHM reduction must exceed 40%: {} basis points",
            storage_comparison["logical_savings_basis_points"]
        ));
    }
    if !allocated_target_met {
        blockers.push(format!(
            "allocated DB/WAL/SHM reduction must exceed 40%: {} basis points",
            storage_comparison["allocated_savings_basis_points"]
        ));
    }

    let unsupported = if profile.mode == "tool-heavy" {
        vec!["native usage facts are absent from this workload"]
    } else {
        vec!["tool lifecycle facts are absent from this workload"]
    };
    let fixture_contract_matched = expected_projection
        .iter()
        .all(|projection| projection["matched"] == true)
        && fixture_logical_digest_matched;
    let read_equivalence = history["matched"] == true
        && session_history["matched"] == true
        && sessions["matched"] == true
        && usage["matched"] == true
        && history["complete"] == true
        && session_history["complete"] == true
        && sessions["complete"] == true
        && usage["complete"] == true;
    let qualified = session_index_path == SessionIndexPath::FullOrder
        && !page_size_diagnostic_only
        && fixture_contract_matched
        && read_equivalence
        && target_met
        && blockers.is_empty();
    json!({
        "profile": profile.name,
        "status": if session_index_path == SessionIndexPath::HybridPromoted {
            "hybrid_session_index_diagnostic_only"
        } else if session_index_path == SessionIndexPath::NarrowTimeOnly {
            "session_index_path_diagnostic_only"
        } else if qualified {
            "qualified"
        } else if page_size_diagnostic_only {
            "page_size_sensitivity_diagnostic_only"
        } else {
            "measurement_only_not_qualified"
        },
        "qualification_claim": if session_index_path == SessionIndexPath::HybridPromoted {
            "none; test-only hybrid session-index path is diagnostic only"
        } else if session_index_path == SessionIndexPath::NarrowTimeOnly {
            "none; narrow session-index path is diagnostic only"
        } else if page_size_diagnostic_only {
            "none; page-size sensitivity measurement is diagnostic only"
        } else if qualified {
            "qualified at the default SQLite page size"
        } else {
            "not qualified"
        },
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
        "candidate_session_index_path": session_index_path.label(),
        "session_index_path_diagnostic_only": session_index_path != SessionIndexPath::FullOrder,
        "admission": {
            "matched_batch_digest_inputs": true,
            "v1_and_compact_inserted_rows": admitted_observations,
            "retention_actions": 0,
            "retention_state_equivalent": v1_inventory["retention_state"] == compact_inventory["retention_state"],
        },
        "read_equivalence": {
            "all_surfaces_equivalent": read_equivalence,
            "c07_observation_history": history,
            "c07_session_scoped_observation_history": session_history,
            "c08_session_roster": sessions,
            "c09_usage_projection": usage,
        },
        "standard_usage_diagnostic": usage_diagnostic,
        "storage": {
            "basis": "raw sealed history.sqlite + history.sqlite-wal + history.sqlite-shm (+ any SQLite journal present)",
            "page_size_bytes": page_size,
            "page_size_sensitivity_diagnostic_only": page_size_diagnostic_only,
            "wal_frames": {
                "v1": v1_wal_frames,
                "compact": compact_wal_frames,
            },
            "target_reduction_percent": 40,
            "target_reduction_requires_both_raw_and_allocated": true,
            "target_met": target_met,
            "raw_target_met": raw_target_met,
            "allocated_target_met": allocated_target_met,
            "target_raw_ceiling_bytes": target_raw_ceiling_bytes,
            "target_raw_headroom_bytes": target_raw_headroom_bytes,
            "target_allocated_ceiling_bytes": target_allocated_ceiling_bytes,
            "target_allocated_headroom_bytes": target_allocated_headroom_bytes,
            "v1": v1_storage,
            "compact": compact_storage,
            "comparison": storage_comparison,
            "session_index_accounting": session_index_accounting,
        },
        "qualified": qualified,
        "qualification_gates": {
            "standard_production_default_usage_complete": if profile.name == "standard" {
                json!(usage["complete"] == true)
            } else {
                Value::Null
            },
            "standard_unbounded_usage_diagnostic_is_test_only": if usage_diagnostic.is_some() {
                json!(true)
            } else {
                Value::Null
            },
            "unbounded_diagnostic_clears_production_default_gate": false,
            "repeated_default_profile_performance_runs": "pending",
            "qualification_complete": false,
        },
        "blockers": blockers,
        "expected_projection": expected_projection,
        "v1_inventory": v1_inventory,
        "compact_inventory": compact_inventory,
        "sealed_query_row_counts": {
            "v1": v1_sealed_rows,
            "compact": compact_sealed_rows,
        },
        "workload_not_exercised": unsupported,
    })
}

fn expected_full_projection_contract(profile: Profile) -> Value {
    const SCRIPT: &str = r#"
import hashlib
import json
import sys
from collections import Counter
from storage_v2 import expected, source

request = json.loads(sys.argv[1])
config = {
    "mode": request["mode"],
    "seed": request["seed"],
    "sessions": request["sessions"],
    "records": request["records"],
}
digest = hashlib.sha256()
rows = 0
by_kind = Counter()
for source_id in request["source_ids"]:
    prefix = b"[" + source.canonical(source_id) + b","
    for fact in expected.adapter_facts(config):
        encoded = source.canonical(list(fact))
        digest.update(prefix + encoded[1:] + b"\n")
        rows += 1
        by_kind[fact[8]["kind"]] += 1
print(json.dumps({
    "logical_sha256": digest.hexdigest(),
    "rows": rows,
    "by_kind": dict(by_kind),
}, sort_keys=True))
"#;
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../scripts")
        .canonicalize()
        .expect("locate A01 expected projection module");
    let python = std::env::var_os("AGENTURM_PYTHON").unwrap_or_else(|| "python3".into());
    let request = json!({
        "mode": profile.mode,
        "seed": A01_SEED,
        "sessions": profile.source_sessions(),
        "records": profile.per_source(),
        "source_ids": A01_SOURCE_IDS,
    });
    let output = Command::new(python)
        .arg("-c")
        .arg(SCRIPT)
        .arg(request.to_string())
        .env("PYTHONPATH", &scripts)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .expect("run A01 full-fixture expected projection contract");
    assert!(
        output.status.success(),
        "A01 full-fixture expected projection failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("parse A01 full-fixture expected projection")
}

fn run_a01_source(
    profile: Profile,
    source_id: &str,
    source_root: &Path,
    mut admit: impl FnMut(ObservationBatch),
) -> usize {
    create_private_dir(source_root);
    let config = json!({
        "mode": profile.mode,
        "seed": A01_SEED,
        "sessions": profile.source_sessions(),
        "records": profile.per_source(),
    });
    fs::write(
        source_root.join("source.json"),
        serde_json::to_vec(&config).expect("encode A01 source config"),
    )
    .expect("write A01 source config");

    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../scripts/storage_v2/source.py")
        .canonicalize()
        .expect("locate checked-in A01 source producer");
    let python = std::env::var_os("AGENTURM_PYTHON").unwrap_or_else(|| "python3".into());
    let mut child = Command::new(python)
        .arg("-I")
        .arg("-B")
        .arg(script)
        .env("AGENTURM_PLUGIN_SOURCE_ROOT", source_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start checked-in A01 source producer");
    let mut producer = ProducerProcess::new(&mut child);
    producer.send(&json!({"type": "hello", "protocol": 1}));
    let hello = producer.receive();
    assert_eq!(hello["type"], "hello_ack");
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["plugin_id"], "fixture.storage-v2");
    assert_eq!(
        hello["features"],
        json!(["source-adapter/1", "configured-root/1"])
    );

    let mut cursor = String::new();
    let mut observed = 0usize;
    while observed < profile.per_source() {
        producer.send(&json!({
            "type": "poll",
            "protocol": 1,
            "source_id": source_id,
            "cursor": cursor,
            "max_records": A01_POLL_RECORDS,
            "max_bytes": A01_FRAME_BYTES,
        }));
        let reply = producer.receive();
        assert_eq!(reply["type"], "batch");
        assert_eq!(reply["protocol"], 1);
        assert_eq!(reply["source_id"], source_id);
        let records = reply["records"]
            .as_array()
            .expect("A01 producer records array");
        assert!(
            !records.is_empty(),
            "A01 producer returned an empty partial batch"
        );
        assert!(records.len() <= A01_POLL_RECORDS);
        let next_cursor = required_str(&reply, "cursor").to_owned();
        let start = cursor.parse::<usize>().unwrap_or(0);
        let next = next_cursor.parse::<usize>().expect("decimal A01 cursor");
        assert_eq!(
            next - start,
            records.len(),
            "A01 cursor advances by records"
        );
        assert!(next <= profile.per_source());
        let observations = records.iter().map(decode_a01_record).collect::<Vec<_>>();
        let batch = ObservationBatch::new_deterministic(
            source_id,
            (!cursor.is_empty()).then(|| cursor.clone()),
            next_cursor.clone(),
            observations,
        )
        .expect("build validated deterministic A01 admission batch");
        observed += records.len();
        cursor = next_cursor;
        admit(batch);
        producer.send(&json!({
            "type": "ack",
            "protocol": 1,
            "source_id": source_id,
            "cursor": cursor,
        }));
    }
    producer.send(&json!({"type": "stop", "protocol": 1}));
    producer.finish();
    assert_eq!(observed, profile.per_source());
    observed
}

fn decode_a01_record(record: &Value) -> StoredObservation {
    let identity = &record["identity"];
    let payload = &record["payload"];
    let kind = match required_str(record, "kind") {
        "usage" => ObservationKind::Usage {
            input_tokens: payload.get("input_tokens").and_then(Value::as_u64),
            output_tokens: payload.get("output_tokens").and_then(Value::as_u64),
            cache_read_tokens: payload.get("cache_read_tokens").and_then(Value::as_u64),
            cache_write_tokens: payload.get("cache_write_tokens").and_then(Value::as_u64),
            total_tokens: payload.get("total_tokens").and_then(Value::as_u64),
        },
        "tool" => ObservationKind::Tool {
            category: required_str(payload, "category").to_owned(),
            result: required_str(payload, "result").to_owned(),
            operation: None,
        },
        kind => panic!("unsupported kind from scoped A01 profile: {kind}"),
    };
    let observed_at_unix_ns = required_str(record, "time_ns")
        .parse()
        .expect("A01 timestamp is canonical decimal u64");
    StoredObservation {
        event_id: required_str(record, "event_id").to_owned(),
        revision: record["revision"]
            .as_u64()
            .and_then(|revision| u32::try_from(revision).ok())
            .expect("A01 revision fits u32"),
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(required_str(identity, "session_id").to_owned()),
            worker_id: identity
                .get("worker_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            turn_id: identity
                .get("turn_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            operation_id: identity
                .get("operation_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
        },
        observed_at_unix_ns,
        kind,
    }
}

fn required_str<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("A01 producer field {field:?} must be a string"))
}

struct ProjectionDigest {
    source_id: String,
    digest: Sha256,
    rows: usize,
    by_kind: BTreeMap<String, usize>,
    previous_key: Option<(String, u32)>,
}

impl ProjectionDigest {
    fn new(source_id: &str) -> Self {
        Self {
            source_id: source_id.to_owned(),
            digest: Sha256::new(),
            rows: 0,
            by_kind: BTreeMap::new(),
            previous_key: None,
        }
    }

    fn update(&mut self, observation: &StoredObservation, combined: &mut Sha256) {
        let key = (observation.event_id.clone(), observation.revision);
        assert!(
            self.previous_key
                .as_ref()
                .is_none_or(|previous| previous <= &key),
            "A01 producer rows must remain in expected.py event/revision order"
        );
        self.previous_key = Some(key);
        let fact = serde_json::to_value(&observation.kind).expect("serialize A01 fact");
        let kind = fact["kind"].as_str().expect("A01 kind discriminator");
        *self.by_kind.entry(kind.to_owned()).or_default() += 1;
        self.rows += 1;
        let projection = json!([
            observation.event_id,
            observation.revision,
            observation.observed_at_unix_ns,
            "session",
            observation.identity.session_id,
            observation.identity.worker_id,
            observation.identity.turn_id,
            observation.identity.operation_id,
            fact,
            null
        ]);
        let encoded = serde_json::to_vec(&projection).expect("encode A01 projected fact");
        let prefix = serde_json::to_vec(&self.source_id).expect("encode A01 source ID");
        for digest in [&mut self.digest, combined] {
            digest.update(b"[");
            digest.update(&prefix);
            digest.update(b",");
            digest.update(&encoded[1..]);
            digest.update(b"\n");
        }
    }

    fn finish(self) -> Value {
        json!({
            "logical_sha256": format!("{:x}", self.digest.finalize()),
            "rows": self.rows,
            "by_kind": self.by_kind,
        })
    }
}

fn expected_projection_contract(profile: Profile, source_id: &str) -> Value {
    const SCRIPT: &str = r#"
import hashlib
import json
import sys
from collections import Counter
from storage_v2 import expected, source

request = json.loads(sys.argv[1])
config = {
    "mode": request["mode"],
    "seed": request["seed"],
    "sessions": request["sessions"],
    "records": request["records"],
}
digest = hashlib.sha256()
prefix = b"[" + source.canonical(request["source_id"]) + b","
rows = 0
by_kind = Counter()
previous = None
for fact in expected.adapter_facts(config):
    key = (fact[0], fact[1])
    if previous is not None and key < previous:
        raise ValueError("A01 expected facts are not in event/revision order")
    previous = key
    encoded = source.canonical(list(fact))
    digest.update(prefix + encoded[1:] + b"\n")
    rows += 1
    by_kind[fact[8]["kind"]] += 1
print(json.dumps({
    "logical_sha256": digest.hexdigest(),
    "rows": rows,
    "by_kind": dict(by_kind),
}, sort_keys=True))
"#;
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../scripts")
        .canonicalize()
        .expect("locate A01 expected projection module");
    let python = std::env::var_os("AGENTURM_PYTHON").unwrap_or_else(|| "python3".into());
    let request = json!({
        "mode": profile.mode,
        "seed": A01_SEED,
        "sessions": profile.source_sessions(),
        "records": profile.per_source(),
        "source_id": source_id,
    });
    let output = Command::new(python)
        .arg("-B")
        .arg("-c")
        .arg(SCRIPT)
        .arg(serde_json::to_string(&request).expect("encode A01 expected projection request"))
        .current_dir(scripts)
        .output()
        .expect("run A01 expected projection contract");
    assert!(
        output.status.success(),
        "A01 expected projection failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("decode A01 expected projection evidence")
}

fn verify_observation_pages(
    v1: &Store,
    compact: &SyntheticCandidateFixture,
    expected_rows: usize,
) -> Value {
    let mut query = ObservationQuery::latest(HISTORY_PAGE_SIZE);
    let mut rows = 0usize;
    let mut pages = 0usize;
    let mut digest = Sha256::new();
    loop {
        let v1_page: ObservationPage = match v1.query_observations(&query) {
            Ok(page) => page,
            Err(error) => {
                return json!({
                    "matched": false,
                    "complete": false,
                    "rows": rows,
                    "pages": pages,
                    "blockers": [format!("V1 C07 page {pages} failed: {error}")],
                });
            }
        };
        let compact_page = match compact.query_observations(&query) {
            Ok(page) => page,
            Err(error) => {
                return json!({
                    "matched": false,
                    "complete": false,
                    "rows": rows,
                    "pages": pages,
                    "blockers": [format!("compact C07 page {pages} failed: {error}")],
                });
            }
        };
        if compact_page != v1_page {
            return json!({
                "matched": false,
                "complete": false,
                "rows": rows + v1_page.observations.len(),
                "pages": pages + 1,
                "blockers": [format!("C07 V1/compact page {pages} differs")],
            });
        }
        rows += v1_page.observations.len();
        pages += 1;
        digest.update(
            serde_json::to_vec(&v1_page.observations).expect("serialize one bounded C07 page"),
        );
        digest.update(b"\n");

        if !v1_page.has_more {
            let complete = rows == expected_rows;
            let blockers = if complete {
                Vec::new()
            } else {
                vec![format!(
                    "C07 paged {rows} rows; expected exact A01 count {expected_rows}"
                )]
            };
            return json!({
                "matched": true,
                "complete": complete,
                "rows": rows,
                "pages": pages,
                "page_limit": HISTORY_PAGE_SIZE,
                "logical_sha256": format!("{:x}", digest.finalize()),
                "blockers": blockers,
            });
        }
        let Some(before) = v1_page.older_position() else {
            return json!({
                "matched": false,
                "complete": false,
                "rows": rows,
                "pages": pages,
                "blockers": ["C07 reports more rows but supplies no older cursor"],
            });
        };
        query = ObservationQuery {
            snapshot_id: Some(v1_page.snapshot_id),
            before: Some(before),
            ..ObservationQuery::latest(HISTORY_PAGE_SIZE)
        };
    }
}

/// Reads every canonical A01 observation again through its exact source and
/// session. This makes the hybrid C07 path exercise the full 20,000-row
/// fixture, pinned to one roster snapshot, rather than only testing the global
/// time-index path.
fn verify_session_observation_pages(
    v1: &Store,
    compact: &SyntheticCandidateFixture,
    expected_rows: usize,
) -> Value {
    const SESSION_PAGE_LIMIT: usize = 64;
    let roster = match v1.query_sessions(&SessionQuery::latest(256)) {
        Ok(page) => page,
        Err(error) => {
            return json!({
                "matched": false,
                "complete": false,
                "rows": 0,
                "sessions": 0,
                "pages": 0,
                "blockers": [format!("V1 C08 roster for scoped C07 reads failed: {error}")],
            });
        }
    };
    let mut rows = 0usize;
    let mut pages = 0usize;
    let mut matched = true;
    let mut blockers = Vec::new();
    let mut digest = Sha256::new();
    for session in &roster.sessions {
        let harness_id = session.harness_id.as_str().to_owned();
        let session_id = session.session_id.clone();
        let mut query = ObservationQuery {
            harness_id: Some(harness_id.clone()),
            session_id: Some(session_id.clone()),
            snapshot_id: Some(roster.snapshot_id),
            limit: SESSION_PAGE_LIMIT,
            before: None,
        };
        loop {
            let v1_page = match v1.query_observations(&query) {
                Ok(page) => page,
                Err(error) => {
                    matched = false;
                    blockers.push(format!(
                        "V1 C07 scoped page {pages} failed for {harness_id}/{session_id}: {error}"
                    ));
                    break;
                }
            };
            let compact_page = match compact.query_observations(&query) {
                Ok(page) => page,
                Err(error) => {
                    matched = false;
                    blockers.push(format!(
                        "compact C07 scoped page {pages} failed for {harness_id}/{session_id}: {error}"
                    ));
                    break;
                }
            };
            if compact_page != v1_page {
                matched = false;
                blockers.push(format!(
                    "C07 V1/compact scoped page {pages} differs for {harness_id}/{session_id}"
                ));
            }
            rows += v1_page.observations.len();
            pages += 1;
            digest.update(
                serde_json::to_vec(&v1_page.observations)
                    .expect("serialize one bounded scoped C07 page"),
            );
            digest.update(b"\n");
            if !v1_page.has_more {
                break;
            }
            let Some(before) = v1_page.older_position() else {
                matched = false;
                blockers.push(format!(
                    "C07 scoped page for {harness_id}/{session_id} has_more without a cursor"
                ));
                break;
            };
            query = ObservationQuery {
                harness_id: Some(harness_id.clone()),
                session_id: Some(session_id.clone()),
                snapshot_id: Some(v1_page.snapshot_id),
                before: Some(before),
                limit: SESSION_PAGE_LIMIT,
            };
        }
    }
    let complete = roster.sessions.len() == 200 && rows == expected_rows;
    if !complete {
        blockers.push(format!(
            "C07 scoped reads covered {} rows across {} sessions; expected {expected_rows} rows across 200 sessions",
            rows,
            roster.sessions.len()
        ));
    }
    json!({
        "matched": matched,
        "complete": complete,
        "rows": rows,
        "sessions": roster.sessions.len(),
        "pages": pages,
        "page_limit": SESSION_PAGE_LIMIT,
        "snapshot_id": roster.snapshot_id,
        "logical_sha256": format!("{:x}", digest.finalize()),
        "blockers": blockers,
    })
}

fn session_index_accounting(connection: &Connection, path: SessionIndexPath) -> Value {
    let measurement = v2_indexes::measure_observation_storage(connection)
        .expect("measure synthetic candidate session-index storage with dbstat");
    let bytes = |name: &str| measurement.index_bytes.get(name).copied().unwrap_or(0);
    let (promoted_groups, promoted_rows, group_table_bytes) =
        if path == SessionIndexPath::HybridPromoted {
            let groups = connection
                .query_row(
                    "SELECT COUNT(*) FROM agenturm_c10_dense_session_groups",
                    [],
                    |row| row.get::<_, u64>(0),
                )
                .expect("count promoted C10 session groups");
            let rows = connection
                .query_row(
                    "SELECT COUNT(*) FROM agenturm_observations
                     WHERE c10_test_order_promoted = 1",
                    [],
                    |row| row.get::<_, u64>(0),
                )
                .expect("count promoted C10 session observations");
            let group_bytes = connection
                .query_row(
                    "SELECT COALESCE(SUM(pgsize), 0)
                     FROM dbstat WHERE name = 'agenturm_c10_dense_session_groups'",
                    [],
                    |row| row.get::<_, u64>(0),
                )
                .expect("measure C10 promoted-group table bytes");
            (groups, rows, group_bytes)
        } else {
            (0, 0, 0)
        };
    let narrow_index_bytes = bytes("agenturm_observations_by_session");
    let dense_order_index_bytes = bytes("agenturm_observations_by_dense_session");
    json!({
        "method": "SQLite dbstat committed page bytes; group counts are exact row counts",
        "observation_table_bytes": measurement.observation_table_bytes,
        "narrow_session_time_index_bytes": narrow_index_bytes,
        "promoted_dense_order_index_bytes": dense_order_index_bytes,
        "promoted_group_table_bytes": group_table_bytes,
        "hybrid_order_sidecar_bytes": dense_order_index_bytes + group_table_bytes,
        "session_index_and_sidecar_bytes": narrow_index_bytes
            + dense_order_index_bytes + group_table_bytes,
        "original_full_order_index_bytes": if path == SessionIndexPath::FullOrder {
            narrow_index_bytes
        } else {
            0
        },
        "promoted_group_count": promoted_groups,
        "promoted_observation_count": promoted_rows,
        "all_secondary_index_bytes": measurement.secondary_index_bytes,
        "all_index_bytes": measurement.all_index_bytes,
        "dbstat_total_bytes": measurement.dbstat_total_bytes,
    })
}

fn verify_sessions(
    v1: &Store,
    compact: &SyntheticCandidateFixture,
    expected_sessions: usize,
) -> Value {
    let v1_page = match v1.query_sessions(&SessionQuery::latest(256)) {
        Ok(page) => page,
        Err(error) => {
            return json!({
                "matched": false,
                "complete": false,
                "blockers": [format!("V1 C08 roster read failed: {error}")],
            });
        }
    };
    let compact_page = match compact.query_sessions(&SessionQuery::latest(256)) {
        Ok(page) => page,
        Err(error) => {
            return json!({
                "matched": false,
                "complete": false,
                "blockers": [format!("compact C08 roster read failed: {error}")],
            });
        }
    };
    let matched = v1_page == compact_page;
    let complete = v1_page.sessions.len() == expected_sessions
        && v1_page.next_before.is_none()
        && !v1_page.lifecycle_coverage_partial;
    let mut blockers = Vec::new();
    if !matched {
        blockers.push("C08 V1/compact roster pages differ".to_owned());
    }
    if !complete {
        blockers.push(format!(
            "C08 returned {} of {expected_sessions} sessions or marked lifecycle coverage partial",
            v1_page.sessions.len()
        ));
    }
    json!({
        "matched": matched,
        "complete": complete,
        "sessions": v1_page.sessions.len(),
        "has_more": v1_page.next_before.is_some(),
        "lifecycle_coverage_partial": v1_page.lifecycle_coverage_partial,
        "logical_sha256": value_sha256(&v1_page),
        "blockers": blockers,
    })
}

fn verify_usage(
    v1: &Store,
    compact: &SyntheticCandidateFixture,
    query: &UsageHistoryQuery,
) -> Value {
    let v1_usage = match v1.query_usage_history(query, None) {
        Ok(page) => page,
        Err(error) => {
            return json!({
                "matched": false,
                "complete": false,
                "blockers": [format!("V1 C09 usage read failed: {error}")],
            });
        }
    };
    let compact_usage = match compact.query_usage_history(query, None) {
        Ok(page) => page,
        Err(error) => {
            return json!({
                "matched": false,
                "complete": false,
                "blockers": [format!("compact C09 usage read failed: {error}")],
            });
        }
    };
    let matched = v1_usage == compact_usage;
    let complete = !v1_usage.scan_limited && !compact_usage.scan_limited;
    let mut blockers = Vec::new();
    if !matched {
        blockers.push(
            "C09 unscoped V1/compact usage results differ in the bounded seven-day query"
                .to_owned(),
        );
    }
    if !complete {
        blockers.push(format!(
            "C09 unscoped query is scan-limited (V1={}, compact={})",
            v1_usage.scan_limited, compact_usage.scan_limited
        ));
    }
    json!({
        "matched": matched,
        "complete": complete,
        "scope": "bounded unscoped seven-day C09 query",
        "scan_limited": {
            "v1": v1_usage.scan_limited,
            "compact": compact_usage.scan_limited,
        },
        "native_reports": v1_usage.days.iter().map(|day| day.native.reports).sum::<usize>(),
        "logical_sha256": value_sha256(&v1_usage),
        "blockers": blockers,
    })
}

fn measure_standard_usage(
    v1: &Store,
    compact: &SyntheticCandidateFixture,
    query: &UsageHistoryQuery,
) -> Value {
    const BUDGET: usize = 65_536;
    const PAGE_ROWS: usize = 64;
    // Frozen A01 standard fixture: 20,000 facts including 76 corrections.
    const EXPECTED_CURRENT_REPORTS: usize = 19_924;
    let mut reference_work = crate::usage_history::UsageHistoryDiagnosticWork::default();
    let reference = v1
        .query_usage_history_diagnostic_for_test(
            query,
            None,
            BUDGET,
            PAGE_ROWS,
            &mut reference_work,
        )
        .expect("read V1 standard usage diagnostic");
    let (candidate, compact_work) = crate::v2_projections::query_usage_history_diagnostic_for_test(
        compact.diagnostic_connection(),
        query,
        BUDGET,
        PAGE_ROWS,
    )
    .expect("read compact standard usage diagnostic");
    let count = |page: &agenturm_kernel::retained_history::UsageHistoryPage| {
        page.days
            .iter()
            .map(|day| day.native.reports)
            .sum::<usize>()
    };
    const BOUNDARY_BUDGET: usize = 64;
    let mut boundary_work = crate::usage_history::UsageHistoryDiagnosticWork::default();
    let boundary_reference = v1
        .query_usage_history_diagnostic_for_test(
            query,
            None,
            BOUNDARY_BUDGET,
            PAGE_ROWS,
            &mut boundary_work,
        )
        .expect("read budget-limited V1 standard usage diagnostic");
    let (boundary_candidate, _) = crate::v2_projections::query_usage_history_diagnostic_for_test(
        compact.diagnostic_connection(),
        query,
        BOUNDARY_BUDGET,
        PAGE_ROWS,
    )
    .expect("read budget-limited compact standard usage diagnostic");
    assert!(!boundary_work.exhausted);
    assert!(boundary_reference.scan_limited && boundary_candidate.scan_limited);
    assert_eq!(count(&boundary_reference), BOUNDARY_BUDGET);
    assert!(count(&boundary_candidate) <= BOUNDARY_BUDGET);
    json!({
        "qualification_claim": "none; test-only usage diagnostic",
        "expected_native_reports": EXPECTED_CURRENT_REPORTS,
        "budget": BUDGET,
        "page_rows": PAGE_ROWS,
        "matched": reference == candidate,
        "complete": !reference.scan_limited && !candidate.scan_limited
            && count(&reference) == EXPECTED_CURRENT_REPORTS
            && count(&candidate) == EXPECTED_CURRENT_REPORTS,
        "boundary_control": {
            "budget": BOUNDARY_BUDGET,
            "v1_native_reports": count(&boundary_reference),
            "compact_native_reports": count(&boundary_candidate),
            "both_scan_limited": true,
        },
        "v1": {
            "native_reports": count(&reference),
            "scan_limited": reference.scan_limited,
            "rows_seen": reference_work.rows_seen,
            "page_queries": reference_work.page_queries,
            "raw_vm_steps": reference_work.sqlite_vm_steps,
            "exhausted": reference_work.exhausted,
            "query_plan": reference_work.query_plan,
            "cursor_query_plan": reference_work.cursor_query_plan,
        },
        "compact": {
            "native_reports": count(&candidate),
            "scan_limited": candidate.scan_limited,
            "work": compact_work,
        },
    })
}

fn append_check_blockers(name: &str, check: &Value, blockers: &mut Vec<String>) {
    if let Some(items) = check["blockers"].as_array() {
        blockers.extend(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|detail| format!("{name}: {detail}")),
        );
    }
}

fn compare_storage(v1: &Value, compact: &Value) -> Value {
    let v1_logical = v1["logical_bytes"].as_u64();
    let compact_logical = compact["logical_bytes"].as_u64();
    let v1_allocated = v1["allocated_bytes"].as_u64();
    let compact_allocated = compact["allocated_bytes"].as_u64();
    let logical_savings = v1_logical
        .zip(compact_logical)
        .and_then(|(baseline, candidate)| savings_basis_points(baseline, candidate));
    let allocated_savings = v1_allocated
        .zip(compact_allocated)
        .and_then(|(baseline, candidate)| savings_basis_points(baseline, candidate));
    json!({
        "logical_bytes": {
            "v1": v1_logical,
            "compact": compact_logical,
        },
        "allocated_bytes": {
            "v1": v1_allocated,
            "compact": compact_allocated,
        },
        "logical_savings_basis_points": logical_savings,
        "allocated_savings_basis_points": allocated_savings,
    })
}

fn savings_basis_points(baseline: u64, candidate: u64) -> Option<i64> {
    (baseline != 0)
        .then(|| (((baseline as i128 - candidate as i128) * 10_000) / baseline as i128) as i64)
}

fn storage_reduction_exceeds_40_percent(baseline: u64, candidate: u64) -> bool {
    baseline > 0 && u128::from(candidate) * 10_000 < u128::from(baseline) * 6_000
}

fn maximum_bytes_for_strict_40_percent_reduction(baseline: u64) -> Option<u64> {
    (baseline > 0).then(|| ((u128::from(baseline) * 3 - 1) / 5) as u64)
}

fn storage_target_met(
    raw_baseline: u64,
    raw_candidate: u64,
    allocated_baseline: u64,
    allocated_candidate: u64,
) -> bool {
    storage_reduction_exceeds_40_percent(raw_baseline, raw_candidate)
        && storage_reduction_exceeds_40_percent(allocated_baseline, allocated_candidate)
}

fn command_output(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn hardware_description() -> String {
    if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo")
        && let Some(model) = cpuinfo
            .lines()
            .find_map(|line| {
                line.strip_prefix("model name").and_then(|rest| {
                    rest.split_once(':')
                        .map(|(_, value)| value.trim().to_owned())
                })
            })
            .filter(|value| !value.is_empty())
    {
        return format!("{model}; {}", command_output("uname", &["-srm"]));
    }
    command_output("uname", &["-srm"])
}

fn runtime_conditions(
    profile: Profile,
    batches: usize,
    fixture_logical_sha256: &str,
    fixture_logical_digest_matched: bool,
) -> Value {
    let candidate_executable = std::env::current_exe().ok();
    let candidate_sha256 = candidate_executable.as_deref().map(hash_file);
    let baseline_executable = std::env::var_os("AGENTURM_C10_BASELINE_BINARY")
        .map(PathBuf::from)
        .or_else(|| candidate_executable.clone());
    let baseline_sha256 = baseline_executable.as_deref().map(hash_file);
    let candidate_source_sha = std::env::var("AGENTURM_C10_SOURCE_SHA").ok();
    let baseline_source_sha = std::env::var("AGENTURM_C10_BASELINE_SOURCE_SHA").ok();
    json!({
        "seed": A01_SEED,
        "retention": "unpruned",
        "hardware": hardware_description(),
        "os": format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        "compiler": command_output("rustc", &["--version"]),
        "journal_mode": "wal",
        "sqlite_version": rusqlite::version(),
        "source_sha": candidate_source_sha,
        "baseline_binary_sha256": baseline_sha256,
        "candidate_binary_sha256": candidate_sha256,
        "baseline_binary": {
            "path": baseline_executable.as_ref().map(|path| path.display().to_string()),
            "sha256": baseline_sha256,
            "source_sha": baseline_source_sha,
        },
        "candidate_binary": {
            "path": candidate_executable.as_ref().map(|path| path.display().to_string()),
            "sha256": candidate_sha256,
            "source_sha": candidate_source_sha,
        },
        "distinct_baseline_and_candidate_binaries": baseline_sha256 != candidate_sha256,
        "fixture_family": profile.name,
        "fixture_logical_sha256": fixture_logical_sha256,
        "fixture_logical_digest_matches_a01": fixture_logical_digest_matched,
        "fixture_digests": {
            profile.name: fixture_logical_sha256,
        },
        "sample_counts": {
            "profiles": PROFILES.len(),
            "sources": A01_SOURCE_IDS.len(),
            "observations": profile.observations,
            "sessions": profile.sessions,
            "batches": batches,
            "performance_repeats_required": 4,
        },
    })
}

struct ProducerProcess<'a> {
    child: &'a mut Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    finished: bool,
}

impl<'a> ProducerProcess<'a> {
    fn new(child: &'a mut Child) -> Self {
        Self {
            stdin: child.stdin.take().expect("A01 producer stdin"),
            stdout: child.stdout.take().expect("A01 producer stdout"),
            child,
            finished: false,
        }
    }

    fn send(&mut self, value: &Value) {
        let body = serde_json::to_vec(value).expect("encode A01 protocol request");
        assert!(body.len() <= A01_FRAME_BYTES);
        self.stdin
            .write_all(&(body.len() as u32).to_be_bytes())
            .and_then(|()| self.stdin.write_all(&body))
            .and_then(|()| self.stdin.flush())
            .expect("write A01 protocol request");
    }

    fn receive(&mut self) -> Value {
        let mut prefix = [0; 4];
        self.stdout
            .read_exact(&mut prefix)
            .expect("read A01 protocol frame size");
        let size = u32::from_be_bytes(prefix) as usize;
        assert!((1..=A01_FRAME_BYTES).contains(&size));
        let mut body = vec![0; size];
        self.stdout
            .read_exact(&mut body)
            .expect("read A01 protocol frame");
        serde_json::from_slice(&body).expect("decode A01 protocol frame JSON")
    }

    fn finish(&mut self) {
        let status = self
            .child
            .wait()
            .unwrap_or_else(|error| panic!("wait for A01 source producer: {error}"));
        self.finished = true;
        assert!(status.success(), "A01 source producer exited with {status}");
    }
}

impl Drop for ProducerProcess<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn database_inventory(connection: &Connection) -> Value {
    let journal_mode: String = pragma(connection, "journal_mode");
    let synchronous: i64 = pragma(connection, "synchronous");
    let wal_autocheckpoint: i64 = pragma(connection, "wal_autocheckpoint");
    let page_size: i64 = pragma(connection, "page_size");
    let page_count: i64 = pragma(connection, "page_count");
    let freelist_count: i64 = pragma(connection, "freelist_count");
    let retention_state = connection
        .prepare(
            "SELECT singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
             FROM agenturm_retention_state ORDER BY singleton",
        )
        .expect("prepare SQLite retention-state evidence")
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .expect("query SQLite retention-state evidence")
        .map(|row| row.expect("read SQLite retention-state evidence"))
        .collect::<Vec<_>>();
    let mut statement = connection
        .prepare(
            "SELECT name FROM sqlite_schema
             WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("list SQLite fixture tables");
    let tables = statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query SQLite fixture table list")
        .map(|row| row.expect("read SQLite fixture table name"))
        .map(|name| {
            let escaped = name.replace('"', "\"\"");
            let sql = format!("SELECT COUNT(*) FROM \"{escaped}\"");
            let rows: i64 = connection
                .query_row(&sql, [], |row| row.get(0))
                .expect("count SQLite fixture table rows");
            (name, rows)
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    json!({
        "journal_mode": journal_mode,
        "synchronous": synchronous,
        "wal_autocheckpoint": wal_autocheckpoint,
        "page_size": page_size,
        "page_count": page_count,
        "page_bytes": page_size as u64 * page_count as u64,
        "freelist_count": freelist_count,
        "retention_state": retention_state,
        "tables": tables,
    })
}

fn pragma<T: rusqlite::types::FromSql>(connection: &Connection, name: &str) -> T {
    connection
        .pragma_query_value(None, name, |row| row.get(0))
        .unwrap_or_else(|error| panic!("read SQLite PRAGMA {name}: {error}"))
}

fn seal_sqlite_files(live_database: &Path, destination: &Path) {
    let filename = live_database.file_name().expect("database filename");
    let mut required = BTreeMap::new();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut source_name = filename.to_os_string();
        source_name.push(suffix);
        let source = live_database.with_file_name(source_name);
        if suffix.is_empty() || source.exists() {
            let target = destination.join(source.file_name().expect("SQLite file name"));
            fs::copy(&source, &target).unwrap_or_else(|error| {
                panic!(
                    "seal SQLite file {} to {}: {error}",
                    source.display(),
                    target.display()
                )
            });
            File::open(&target)
                .and_then(|file| file.sync_all())
                .expect("sync sealed SQLite file");
            if matches!(suffix, "-wal" | "-shm") {
                required.insert(suffix, true);
            }
        }
    }
    assert!(required.contains_key("-wal"), "preserve SQLite WAL sidecar");
    assert!(required.contains_key("-shm"), "preserve SQLite SHM sidecar");
    File::open(destination)
        .and_then(|directory| directory.sync_all())
        .expect("sync sealed SQLite snapshot directory");
}

fn verify_sealed_snapshot(database: &Path) -> Value {
    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap_or_else(|error| {
            panic!(
                "open sealed SQLite snapshot {}: {error}",
                database.display()
            )
        });
    let tables = table_inventory(&connection);
    let observations = table_rows(&connection, "agenturm_observations");
    let receipts = table_rows(&connection, "agenturm_ingest_receipts");
    json!({
        "observations": observations,
        "receipts": receipts,
        "tables": tables,
    })
}

fn table_rows(connection: &Connection, table: &str) -> i64 {
    connection
        .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
            row.get(0)
        })
        .unwrap_or_else(|error| panic!("count sealed table {table}: {error}"))
}

fn snapshot_file_inventory(directory: &Path) -> Value {
    let mut files = serde_json::Map::new();
    let mut logical_bytes = 0u64;
    let mut allocated_bytes = Some(0u64);
    for name in [
        "history.sqlite",
        "history.sqlite-wal",
        "history.sqlite-shm",
        "history.sqlite-journal",
    ] {
        let path = directory.join(name);
        if !path.exists() {
            if name == "history.sqlite-journal" {
                continue;
            }
            panic!("required sealed SQLite file {} is missing", path.display());
        }
        let metadata = fs::metadata(&path)
            .unwrap_or_else(|error| panic!("stat sealed file {}: {error}", path.display()));
        let bytes = metadata.len();
        logical_bytes += bytes;
        let allocated = allocated_file_bytes(&metadata);
        allocated_bytes = allocated_bytes
            .zip(allocated)
            .map(|(total, bytes)| total + bytes);
        let digest = hash_file(&path);
        files.insert(
            name.to_owned(),
            json!({
                "logical_bytes": bytes,
                "allocated_bytes": allocated,
                "sha256": digest,
            }),
        );
    }
    json!({
        "files": files,
        "logical_bytes": logical_bytes,
        "allocated_bytes": allocated_bytes,
    })
}

fn wal_frame_count(storage: &Value, page_size: u32) -> u64 {
    let wal_bytes = storage["files"]["history.sqlite-wal"]["logical_bytes"]
        .as_u64()
        .expect("sealed WAL logical size");
    let payload_bytes = wal_bytes
        .checked_sub(32)
        .expect("SQLite WAL contains its 32-byte header");
    let frame_bytes = u64::from(page_size) + 24;
    assert_eq!(
        payload_bytes % frame_bytes,
        0,
        "sealed WAL size must contain complete frames at the selected page size"
    );
    payload_bytes / frame_bytes
}

fn hash_file(path: &Path) -> String {
    let mut file = File::open(path)
        .unwrap_or_else(|error| panic!("open {} for hashing: {error}", path.display()));
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let bytes = file
            .read(&mut buffer)
            .unwrap_or_else(|error| panic!("hash {}: {error}", path.display()));
        if bytes == 0 {
            break;
        }
        digest.update(&buffer[..bytes]);
    }
    format!("{:x}", digest.finalize())
}

#[cfg(unix)]
fn allocated_file_bytes(metadata: &fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(metadata.blocks().saturating_mul(512))
}

#[cfg(not(unix))]
fn allocated_file_bytes(_metadata: &fs::Metadata) -> Option<u64> {
    None
}

fn table_inventory(connection: &Connection) -> Value {
    let mut statement = connection
        .prepare(
            "SELECT name FROM sqlite_schema
             WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("list sealed SQLite fixture tables");
    let tables = statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query sealed SQLite fixture table list")
        .map(|row| row.expect("read sealed SQLite fixture table name"))
        .map(|name| {
            let escaped = name.replace('"', "\"\"");
            let sql = format!("SELECT COUNT(*) FROM \"{escaped}\"");
            let rows: i64 = connection
                .query_row(&sql, [], |row| row.get(0))
                .expect("count sealed SQLite fixture table rows");
            (name, rows)
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    json!(tables)
}

fn value_sha256<T: serde::Serialize>(value: &T) -> String {
    let encoded = serde_json::to_vec(value).expect("serialize logical read evidence");
    format!("{:x}", Sha256::digest(encoded))
}

fn write_report(output_root: &Path, profiles: &[Value]) {
    let report = json!({
        "schema": "agenturm-storage-v2-c10-disk-qualification/1",
        "qualification": "full-fixture measurement only; each profile is diagnostic-only; the current storage target is strictly over 40%, while parity, recovery, candidate integration and performance gates remain separate",
        "overall_status": if profiles.iter().all(|profile| profile["qualified"] == true) {
            "qualified"
        } else {
            "measurement_only_not_qualified"
        },
        "seed": A01_SEED,
        "profiles": profiles,
        "unsupported": [
            "A01 large, telemetry-heavy, payload-heavy, and long-id workloads",
            "OTLP ingestion, telemetry payloads, linked traces, host inventory, retention pruning, and migration",
            "production runtime collection/decoder path; batches come from the checked-in A01 source.py framed producer and are admitted directly to both stores"
        ],
    });
    write_json_atomic(&output_root.join("report.json"), &report);
}

fn write_json_atomic(path: &Path, value: &Value) {
    let temporary = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value).expect("serialize qualification report");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .expect("create new qualification report temporary");
    file.write_all(&bytes).expect("write qualification report");
    file.sync_all().expect("sync qualification report");
    fs::rename(&temporary, path).expect("publish qualification report");
}

#[test]
fn c10_disk_constructor_refuses_existing_database_and_sidecars() {
    let root = temp_directory();
    let database = root.join("operator.sqlite");
    fs::write(&database, b"preserve operator bytes").expect("write sentinel database");
    assert!(SyntheticCandidateFixture::create_new_disk(&database).is_err());
    assert_eq!(
        fs::read(&database).expect("operator database remains"),
        b"preserve operator bytes"
    );

    let sidecar_database = root.join("fresh.sqlite");
    fs::write(
        format!("{}-wal", sidecar_database.display()),
        b"preserve operator sidecar",
    )
    .expect("write sentinel sidecar");
    assert!(SyntheticCandidateFixture::create_new_disk(&sidecar_database).is_err());
    assert!(!sidecar_database.exists());
    assert_eq!(
        fs::read(format!("{}-wal", sidecar_database.display())).expect("operator WAL remains"),
        b"preserve operator sidecar"
    );
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn c10_failed_lease_cleanup_only_removes_the_reserved_inode() {
    let root = temp_directory();

    let owned_path = root.join("owned.sqlite");
    let owned_reservation =
        super::reserve_new_candidate_file(&owned_path).expect("reserve owned database inode");
    super::cleanup_after_lease_acquisition_failure(
        &owned_path,
        &owned_reservation,
        &std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected lease failure",
        ),
    );
    assert!(
        !owned_path.exists(),
        "failed lease acquisition should remove the still-owned reservation",
    );

    let contested_path = root.join("contested.sqlite");
    let contested_reservation =
        super::reserve_new_candidate_file(&contested_path).expect("reserve contested database");
    super::cleanup_after_lease_acquisition_failure(
        &contested_path,
        &contested_reservation,
        &std::io::Error::new(std::io::ErrorKind::WouldBlock, "injected lease contention"),
    );
    assert!(
        contested_path.exists(),
        "lease contention must not unlink a path another writer may own",
    );
    drop(contested_reservation);

    let replaced_path = root.join("replaced.sqlite");
    let moved_reservation = root.join("moved-reservation.sqlite");
    let replaced_reservation =
        super::reserve_new_candidate_file(&replaced_path).expect("reserve replaceable database");
    fs::rename(&replaced_path, &moved_reservation).expect("move reserved inode aside");
    fs::write(&replaced_path, b"preserve replacement").expect("install replacement path");
    super::cleanup_after_lease_acquisition_failure(
        &replaced_path,
        &replaced_reservation,
        &std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected lease failure",
        ),
    );
    assert_eq!(
        fs::read(&replaced_path).expect("replacement remains untouched"),
        b"preserve replacement",
    );
    drop(replaced_reservation);

    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn c10_fresh_creation_rejects_replaced_reservation_before_initialization() {
    use agenturm_storage_lease::WriterLease;

    let root = temp_directory();
    let database = root.join("bound.sqlite");
    let moved = root.join("moved.sqlite");
    let reservation =
        super::reserve_new_candidate_file(&database).expect("reserve compact database");
    let lease = WriterLease::acquire(&database).expect("bind lease to reserved database");
    assert!(
        super::verify_reserved_identity(&database, &reservation, &lease).is_ok(),
        "lease must bind to the exact reserved inode",
    );

    fs::rename(&database, &moved).expect("move originally reserved inode");
    fs::write(&database, b"replacement must survive cleanup").expect("install replacement");
    assert!(
        super::verify_fresh_reservation(&database, &reservation, &lease).is_err(),
        "replacement between reservation and SQLite initialization must fail closed",
    );
    assert_eq!(
        fs::read(&database).expect("replacement path remains"),
        b"replacement must survive cleanup",
    );
    drop(lease);
    drop(reservation);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn c10_failed_post_lease_identity_check_cleans_the_matching_reservation() {
    use agenturm_storage_lease::WriterLease;

    let root = temp_directory();
    let database = root.join("lease-identity.sqlite");
    let reservation =
        super::reserve_new_candidate_file(&database).expect("reserve compact database");
    let lease = WriterLease::acquire(&database).expect("acquire compact writer lease");

    // Break only the lease lock path after acquisition. The database path
    // still names the original reservation, so guarded cleanup should remove
    // the unusable empty file and leave the replacement lock untouched.
    let lock_path = root.join(".lease-identity.sqlite.agenturm-writer.lock");
    let displaced_lock = root.join("displaced-writer-lock");
    fs::rename(&lock_path, &displaced_lock).expect("displace acquired lock pathname");
    fs::write(&lock_path, b"replacement lock file").expect("install replacement lock file");
    assert!(
        lease.verify_admission().is_err(),
        "lease identity is broken"
    );

    assert!(
        super::verify_fresh_reservation(&database, &reservation, &lease).is_err(),
        "post-lease identity check must fail",
    );
    assert!(
        !database.exists(),
        "failed post-lease check must remove the still-matching reservation",
    );
    assert_eq!(
        fs::read(&lock_path).expect("replacement lock file remains untouched"),
        b"replacement lock file",
    );
    drop(lease);
    drop(reservation);
    fs::remove_file(&lock_path).expect("remove only the test-created lock replacement");
    drop(
        CompactStore::create_fresh(&database)
            .expect("retry succeeds after failed reservation cleanup"),
    );
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[test]
fn compact_disk_entrypoints_fail_closed_without_a_writer_lease() {
    let root = temp_directory();
    let database = root.join("unsupported-platform.sqlite");
    let create_error = match CompactStore::create_fresh(&database) {
        Err(error) => error,
        Ok(_) => panic!("creation must fail without a lease"),
    };
    let open_error = match CompactStore::open_existing(&database) {
        Err(error) => error,
        Ok(_) => panic!("open must fail without a lease"),
    };
    assert!(create_error.to_string().contains("writer lease"));
    assert!(open_error.to_string().contains("writer lease"));
    assert!(
        !database.exists(),
        "unsupported-platform create must not leave a writable database",
    );
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_store_public_entrypoint_is_explicit_and_never_uses_legacy_dispatch() {
    let root = temp_directory();
    let database = root.join("explicit-compact.sqlite");
    let mut compact =
        CompactStore::create_fresh(&database).expect("explicitly create compact schema 36");
    assert_eq!(
        compact.format_contract_version,
        super::COMPACT_SCHEMA36_CONTRACT.format_contract_version
    );
    let telemetry_payload_table: Option<String> = compact
        .connection
        .query_row(
            "SELECT sql FROM sqlite_schema
             WHERE type = 'table' AND name = 'agenturm_telemetry_payloads'",
            [],
            |row| row.get(0),
        )
        .optional()
        .expect("inspect fresh v2 telemetry table");
    assert!(
        telemetry_payload_table.is_some(),
        "fresh format-v2 compact histories include the telemetry table"
    );

    let schema_version: i64 = Connection::open_with_flags(
        &database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .expect("open compact file read-only for version assertion")
    .pragma_query_value(None, "user_version", |row| row.get(0))
    .expect("read compact schema version");
    assert_eq!(schema_version, 36);
    assert_eq!(
        CompactStore::supported_capabilities(),
        &[
            CompactCapability::BatchAdmission,
            CompactCapability::ObservationHistory,
            CompactCapability::TurnHistory,
            CompactCapability::WorkerHistory,
            CompactCapability::SessionRoster,
            CompactCapability::UsageProjection,
        ],
        "the C24 associated function keeps its original capability list",
    );
    assert_eq!(
        compact.available_capabilities(),
        &[
            CompactCapability::BatchAdmission,
            CompactCapability::ObservationHistory,
            CompactCapability::TurnHistory,
            CompactCapability::WorkerHistory,
            CompactCapability::SessionRoster,
            CompactCapability::UsageProjection,
            CompactCapability::TelemetryAdmission,
            CompactCapability::PushExport,
        ]
    );
    for capability in [
        CompactCapability::BatchAdmission,
        CompactCapability::ObservationHistory,
        CompactCapability::TurnHistory,
        CompactCapability::WorkerHistory,
        CompactCapability::SessionRoster,
        CompactCapability::UsageProjection,
        CompactCapability::TelemetryAdmission,
        CompactCapability::PushExport,
    ] {
        compact
            .require_capability(capability)
            .expect("supported compact API capability");
    }
    for (capability, label) in [
        (
            CompactCapability::TelemetryPayloads,
            "telemetry payload bindings",
        ),
        (CompactCapability::EvidenceBlocks, "evidence blocks"),
        (CompactCapability::WorkSummaries, "work summaries"),
        (CompactCapability::ReplayIndex, "replay index"),
        (CompactCapability::UsageRollups, "usage rollups"),
        (CompactCapability::HostRollups, "host rollups"),
        (CompactCapability::ContentGrants, "content grants"),
        (
            CompactCapability::Attention,
            "attention and request resolution",
        ),
        (CompactCapability::Maintenance, "maintenance operations"),
        (CompactCapability::Retention, "retention"),
        (CompactCapability::BackupRestore, "backup/restore"),
        (CompactCapability::Migration, "migration"),
    ] {
        assert!(matches!(
            compact.require_capability(capability),
            Err(StoreError::UnsupportedCompactCapability(message)) if message == label
        ));
    }

    let observed_at = 7 * USAGE_DAY_NS + 80;
    let batch = ObservationBatch::new_deterministic(
        "fixture.explicit-compact",
        None,
        "explicit-cursor-1",
        vec![StoredObservation {
            event_id: "explicit-usage".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-explicit".to_owned()),
                worker_id: Some("worker-explicit".to_owned()),
                turn_id: Some("turn-explicit".to_owned()),
                operation_id: None,
            },
            observed_at_unix_ns: observed_at,
            kind: ObservationKind::Usage {
                input_tokens: Some(11),
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(11),
            },
        }],
    )
    .expect("build deterministic production compact batch");
    compact
        .admit_batch(&batch)
        .expect("compact batch admission");
    assert_eq!(
        compact
            .source_cursor("fixture.explicit-compact")
            .expect("compact source cursor")
            .as_deref(),
        Some("explicit-cursor-1")
    );
    let page = compact
        .query_observations(&ObservationQuery::latest(10))
        .expect("compact C07 history");
    assert_eq!(page.observations.len(), 1);
    let allowed_sources = std::collections::BTreeSet::from([agenturm_kernel::ExtensionId::parse(
        "fixture.explicit-compact",
    )
    .unwrap()]);
    assert_eq!(
        compact
            .query_observations_from_sources(&ObservationQuery::latest(10), &allowed_sources)
            .expect("source-authorized compact C07 page")
            .observations
            .len(),
        1
    );
    let scoped_query = ObservationQuery {
        harness_id: Some("fixture.explicit-compact".to_owned()),
        session_id: Some("session-explicit".to_owned()),
        ..ObservationQuery::latest(10)
    };
    assert_eq!(
        compact
            .query_turn_observations(&scoped_query, "turn-explicit")
            .expect("compact C07 turn page")
            .observations
            .len(),
        1
    );
    assert_eq!(
        compact
            .query_worker_turn_observations(
                &scoped_query,
                "turn-explicit",
                Some("worker-explicit"),
            )
            .expect("compact C07 worker-turn page")
            .observations
            .len(),
        1
    );
    assert_eq!(
        compact
            .query_worker_observations(&scoped_query, Some("worker-explicit"))
            .expect("compact C07 worker page")
            .observations
            .len(),
        1
    );
    let host_source = agenturm_kernel::ExtensionId::parse("host.fixture").unwrap();
    let host_batch = ObservationBatch::new_deterministic(
        host_source.as_str(),
        None,
        "host-cursor-1",
        vec![StoredObservation {
            event_id: "explicit-host-diagnostic".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Source,
                session_id: None,
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: observed_at + 1,
            kind: ObservationKind::HostSample(agenturm_kernel::HostSample {
                boot_id: "13572468-1234-1234-1234-123456789abc".to_owned(),
                hostname: Some("explicit-host".to_owned()),
                platform: Some(agenturm_kernel::HostPlatform::Linux),
                clock_ticks_per_second: None,
                cpu: None,
                load_1m_milli: None,
                load_5m_milli: None,
                load_15m_milli: None,
                memory_total_bytes: None,
                memory_available_bytes: None,
                disk_free_bytes: None,
                disk_total_bytes: None,
                processes: Vec::new(),
                processes_partial: false,
            }),
        }],
    )
    .expect("build source-scoped host diagnostic batch");
    compact
        .admit_batch(&host_batch)
        .expect("admit compact host diagnostic");
    assert_eq!(
        compact
            .query_host_history(&ObservationQuery::latest(10), None)
            .expect("compact C07 host page")
            .observations
            .len(),
        1
    );
    let roster = compact
        .query_sessions(&SessionQuery::latest(10))
        .expect("compact C08 roster");
    assert_eq!(roster.sessions.len(), 1);
    assert_eq!(roster.sessions[0].session_id, "session-explicit");
    assert_eq!(
        compact
            .query_sessions_from_sources(&SessionQuery::latest(10), &allowed_sources)
            .expect("source-authorized compact C08 roster")
            .sessions
            .len(),
        1
    );
    assert_eq!(
        compact
            .query_roster_sessions(&SessionQuery::latest(10))
            .expect("compact C08 roster index")
            .sessions
            .len(),
        1
    );
    assert_eq!(
        compact
            .session_roster_preview(10)
            .expect("compact C08 first-screen roster")
            .sessions
            .len(),
        1
    );
    let usage = compact
        .query_usage_history(
            &UsageHistoryQuery {
                source_id: None,
                session_id: None,
                snapshot_id: None,
                end_unix_ns: observed_at + 1,
            },
            None,
        )
        .expect("compact C09 usage projection");
    assert_eq!(usage.days[6].native.reports, 1);
    drop(compact);

    let reopened =
        CompactStore::open_existing(&database).expect("explicitly reopen compact schema 36");
    assert_eq!(
        reopened
            .query_observations(&ObservationQuery::latest(10))
            .expect("history after compact reopen")
            .observations
            .len(),
        1
    );
    drop(reopened);

    let ordinary = Store::open(&database).expect("ordinary Store dispatches compact schema 36");
    assert_eq!(
        ordinary
            .query_observations(&ObservationQuery::latest(10))
            .expect("history through ordinary compact dispatch")
            .observations
            .len(),
        1
    );
    drop(ordinary);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_store_opens_c24_format_v1_unchanged_with_only_its_original_capabilities() {
    let root = temp_directory();
    let database = root.join("c24-format-v1.sqlite");
    let mut created =
        CompactStore::create_fresh(&database).expect("create a format-v2 compact fixture");
    let usage_batch = ObservationBatch::new_deterministic(
        "fixture.c24-source",
        None,
        "c24-cursor-1",
        vec![StoredObservation {
            event_id: "c24-usage-event".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-c24".to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 7 * USAGE_DAY_NS + 80,
            kind: ObservationKind::Usage {
                input_tokens: Some(17),
                output_tokens: Some(5),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(22),
            },
        }],
    )
    .expect("construct exact C24 fixture batch");
    created
        .admit_batch(&usage_batch)
        .expect("seed existing C07/C08/C09 data");

    created
        .connection
        .execute_batch(
            "DROP TABLE agenturm_telemetry_payloads;
             UPDATE agenturm_store_meta
             SET value = '1'
             WHERE key = 'storage_format_version';",
        )
        .expect("restore the exact C24 format-v1 object inventory");
    assert_eq!(
        super::schema_object_inventory(&created.connection).expect("v1 fixture inventory"),
        super::expected_schema_object_inventory_for_format(
            super::COMPACT_SCHEMA36_V1_CONTRACT.format_contract_version,
        )
        .expect("C24 format-v1 reference inventory")
    );
    let checkpoint: (i64, i64, i64) = created
        .connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("checkpoint the v1 fixture");
    assert_eq!(checkpoint.0, 0, "the v1 fixture checkpoint must complete");
    drop(created);

    let before_open = fs::read(&database).expect("read exact C24 fixture bytes");
    let mut reopened =
        CompactStore::open_existing(&database).expect("open exact C24 format-v1 history");
    assert_eq!(
        reopened.format_contract_version,
        super::COMPACT_SCHEMA36_V1_CONTRACT.format_contract_version
    );
    assert_eq!(
        reopened.available_capabilities(),
        &[
            CompactCapability::BatchAdmission,
            CompactCapability::ObservationHistory,
            CompactCapability::TurnHistory,
            CompactCapability::WorkerHistory,
            CompactCapability::SessionRoster,
            CompactCapability::UsageProjection,
        ]
    );

    let observations = reopened
        .query_observations(&ObservationQuery::latest(10))
        .expect("C07 remains readable")
        .observations;
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0].event_id, "c24-usage-event");

    let sessions = reopened
        .query_sessions(&SessionQuery::latest(10))
        .expect("C08 remains readable")
        .sessions;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "session-c24");

    let usage = reopened
        .query_usage_history(
            &UsageHistoryQuery {
                source_id: None,
                session_id: None,
                snapshot_id: None,
                end_unix_ns: 7 * USAGE_DAY_NS + 100,
            },
            None,
        )
        .expect("C09 remains readable");
    assert_eq!(usage.days[6].native.reports, 1);
    assert_eq!(usage.days[6].native.input_tokens.as_deref(), Some("17"));

    let telemetry_binding = TelemetryBinding {
        source_id: ExtensionId::parse("otlp.c24").expect("valid telemetry source"),
        native_source_id: None,
    };
    let payload = TelemetryPayloadRecord {
        event_id: "c24-telemetry-event".to_owned(),
        payload: TelemetryPayload {
            input: Some("private text".to_owned()),
            output: None,
        },
    };
    assert!(matches!(
        reopened.commit_telemetry_batch(
            &usage_batch,
            &telemetry_binding,
            std::slice::from_ref(&payload),
        ),
        Err(StoreError::UnsupportedCompactCapability(
            "telemetry admission"
        ))
    ));
    let log_binding = TelemetryLogTextBinding::from(&telemetry_binding);
    assert!(matches!(
        reopened.commit_telemetry_log_batch(
            &usage_batch,
            &log_binding,
            std::slice::from_ref(&payload),
        ),
        Err(StoreError::UnsupportedCompactCapability(
            "telemetry admission"
        ))
    ));
    assert!(matches!(
        reopened.commit_push_export(&usage_batch),
        Err(StoreError::UnsupportedCompactCapability(
            "push export admission"
        ))
    ));
    drop(reopened);

    assert_eq!(
        fs::read(&database).expect("read C24 fixture after reopen"),
        before_open,
        "opening and reading format v1 must not migrate or rewrite it"
    );

    let writable_copy = root.join("c24-format-v1-admission-copy.sqlite");
    fs::copy(&database, &writable_copy).expect("copy the exact v1 fixture");
    let mut v1_writer =
        CompactStore::open_existing(&writable_copy).expect("open v1 admission copy");
    let next_batch = ObservationBatch::new_deterministic(
        "fixture.c24-source",
        Some("c24-cursor-1".to_owned()),
        "c24-cursor-2",
        vec![StoredObservation {
            event_id: "c24-second-usage-event".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-c24".to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 7 * USAGE_DAY_NS + 81,
            kind: ObservationKind::Usage {
                input_tokens: Some(3),
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(3),
            },
        }],
    )
    .expect("construct second C24 batch");
    v1_writer
        .admit_batch(&next_batch)
        .expect("C05 admission on v1 must not query the absent C10 table");
    assert!(matches!(
        v1_writer.admit_batch(&next_batch),
        Ok(AdmissionOutcome::Replay { .. })
    ));
    drop(v1_writer);

    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_entrypoint_refuses_legacy_schema35_without_mutation_or_migration() {
    let root = temp_directory();
    let database = root.join("legacy-v1.sqlite");
    drop(Store::open(&database).expect("initialize legacy schema-35 store"));

    let before: i64 = Connection::open_with_flags(
        &database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .expect("open legacy file read-only")
    .pragma_query_value(None, "user_version", |row| row.get(0))
    .expect("read legacy version before compact attempts");
    assert_eq!(before, crate::SCHEMA_VERSION);
    assert!(CompactStore::create_fresh(&database).is_err());
    assert!(CompactStore::open_existing(&database).is_err());

    let after: i64 = Connection::open_with_flags(
        &database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .expect("reopen legacy file read-only")
    .pragma_query_value(None, "user_version", |row| row.get(0))
    .expect("read legacy version after compact attempts");
    assert_eq!(
        after, before,
        "compact entrypoints never migrate legacy files"
    );
    Store::open_read_only(&database).expect("legacy read-only path remains usable");
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[test]
fn c10_storage_reduction_target_uses_exact_integer_boundary() {
    assert!(storage_reduction_exceeds_40_percent(100, 59));
    assert!(!storage_reduction_exceeds_40_percent(100, 60));
    assert!(storage_reduction_exceeds_40_percent(10_001, 6_000));
    assert!(!storage_reduction_exceeds_40_percent(0, 0));
    assert_eq!(maximum_bytes_for_strict_40_percent_reduction(100), Some(59));
    assert_eq!(maximum_bytes_for_strict_40_percent_reduction(101), Some(60));
    assert_eq!(maximum_bytes_for_strict_40_percent_reduction(0), None);
}

#[test]
fn c10_fresh_disk_candidate_creation_is_atomic_and_reopens_as_compact() {
    let root = temp_directory();
    let failed_path = root.join("failed.sqlite");
    let failure = match SyntheticCandidateFixture::create_new_disk_failing_after(
        &failed_path,
        InitializationStage::C06Indexes,
    ) {
        Err(error) => error,
        Ok(_) => panic!("injected partial initialization published a candidate"),
    };
    assert_eq!(
        failure,
        CandidateError::InjectedInitializationFailure("C06 indexes")
    );
    for suffix in ["", "-wal", "-shm", "-journal"] {
        assert!(
            !PathBuf::from(format!("{}{suffix}", failed_path.display())).exists(),
            "failed synthetic initialization left owned file suffix {suffix:?}",
        );
    }

    let database = root.join("fresh-compact.sqlite");
    let created = SyntheticCandidateFixture::create_new_disk(&database)
        .expect("create a fresh compact schema-36 candidate");
    let identity = created
        .history_identity()
        .expect("fresh compact history identity");
    drop(created);

    let mut candidate = SyntheticCandidateFixture::open_existing_disk(&database)
        .expect("reopen exact compact schema through validated lifecycle");
    assert_eq!(
        candidate.history_identity().expect("reopened identity"),
        identity,
        "history identity is stable across a close/reopen",
    );
    let end = 7 * USAGE_DAY_NS + 100;
    let observed_at = end - 20;
    let batch = ObservationBatch {
        request_id: "c10-disk-reopen-request".to_owned(),
        source_id: "fixture.c10-reopen".to_owned(),
        expected_cursor: None,
        next_cursor: "c10-disk-reopen-cursor".to_owned(),
        observations: vec![
            StoredObservation {
                event_id: "c10-disk-reopen-activity".to_owned(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-c10-reopen".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: observed_at,
                kind: ObservationKind::Activity {
                    category: "reopen fixture".to_owned(),
                },
            },
            StoredObservation {
                event_id: "c10-disk-reopen-usage".to_owned(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-c10-reopen".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: observed_at,
                kind: ObservationKind::Usage {
                    input_tokens: Some(3),
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    total_tokens: Some(3),
                },
            },
        ],
    };
    candidate
        .admit_batch(&batch)
        .expect("write compact synthetic batch");
    let initial_history = candidate
        .query_observations(&ObservationQuery::latest(10))
        .expect("read compact synthetic history after reopen");
    assert_eq!(initial_history.observations.len(), 2);
    assert_eq!(
        initial_history
            .observations
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        ["c10-disk-reopen-activity", "c10-disk-reopen-usage"]
    );
    assert!(
        initial_history
            .observations
            .iter()
            .all(|row| row.harness_id.as_str() == "fixture.c10-reopen")
    );
    let initial_snapshot = initial_history.snapshot_id;
    let initial_roster = candidate
        .query_sessions(&SessionQuery::latest(10))
        .expect("read compact roster on reopened connection");
    assert_eq!(initial_roster.snapshot_id, initial_snapshot);
    assert_eq!(initial_roster.sessions.len(), 1);
    assert_eq!(initial_roster.sessions[0].session_id, "session-c10-reopen");
    let usage_query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: None,
        end_unix_ns: end,
    };
    let initial_usage = candidate
        .query_usage_history(&usage_query, None)
        .expect("read compact usage on reopened connection");
    assert_eq!(initial_usage.snapshot_id, initial_snapshot);
    assert_eq!(initial_usage.days[6].native.reports, 1);
    assert_eq!(
        initial_usage.days[6].native.input_tokens.as_deref(),
        Some("3")
    );

    let second = ObservationBatch {
        request_id: "c10-disk-reopen-request-2".to_owned(),
        source_id: "fixture.c10-reopen".to_owned(),
        expected_cursor: Some("c10-disk-reopen-cursor".to_owned()),
        next_cursor: "c10-disk-reopen-cursor-2".to_owned(),
        observations: vec![StoredObservation {
            event_id: "c10-disk-reopen-usage-2".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-c10-reopen".to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: observed_at + 1,
            kind: ObservationKind::Usage {
                input_tokens: Some(7),
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(7),
            },
        }],
    };
    candidate
        .admit_batch(&second)
        .expect("write after validated reopen");
    let pinned_history = candidate
        .query_observations(&ObservationQuery {
            snapshot_id: Some(initial_snapshot),
            ..ObservationQuery::latest(10)
        })
        .expect("read pinned history on the same connection");
    let current_history = candidate
        .query_observations(&ObservationQuery::latest(10))
        .expect("read current history on the same connection");
    assert_eq!(pinned_history.observations.len(), 2);
    assert_eq!(current_history.observations.len(), 3);
    assert_eq!(
        current_history.observations[2].event_id,
        "c10-disk-reopen-usage-2"
    );

    let pinned_roster = candidate
        .query_sessions(&SessionQuery {
            snapshot_id: Some(initial_snapshot),
            ..SessionQuery::latest(10)
        })
        .expect("read pinned roster on the same connection");
    let current_roster = candidate
        .query_sessions(&SessionQuery::latest(10))
        .expect("read current roster on the same connection");
    assert_eq!(pinned_roster.snapshot_id, initial_snapshot);
    assert_eq!(current_roster.snapshot_id, current_history.snapshot_id);

    let pinned_usage = candidate
        .query_usage_history(
            &UsageHistoryQuery {
                snapshot_id: Some(initial_snapshot),
                ..usage_query.clone()
            },
            None,
        )
        .expect("read pinned usage on the same connection");
    let current_usage = candidate
        .query_usage_history(&usage_query, None)
        .expect("read current usage on the same connection");
    assert_eq!(pinned_usage.snapshot_id, initial_snapshot);
    assert_eq!(pinned_usage.days[6].native.reports, 1);
    assert_eq!(current_usage.days[6].native.reports, 2);
    assert_eq!(
        current_usage.days[6].native.input_tokens.as_deref(),
        Some("10")
    );
    candidate.validate_shape().expect("candidate remains exact");
    drop(candidate);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[test]
fn c10_validated_reopen_rejects_wrong_format_without_database_mutation() {
    let root = temp_directory();
    let database = root.join("wrong-format.sqlite");
    {
        let connection = Connection::open(&database).expect("create wrong-format database");
        connection
            .execute_batch(
                "CREATE TABLE sentinel (value TEXT NOT NULL);
                 INSERT INTO sentinel(value) VALUES ('preserve me');
                 PRAGMA user_version = 35;",
            )
            .expect("write wrong-format sentinel");
    }
    let before = fs::read(&database).expect("read wrong-format baseline");

    assert!(matches!(
        SyntheticCandidateFixture::open_existing_disk(&database),
        Err(CandidateError::SchemaMismatch(_))
    ));
    assert_eq!(
        fs::read(&database).expect("read wrong-format database after rejection"),
        before,
        "validated reopen must not rewrite an unrecognized input",
    );
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !PathBuf::from(format!("{}{suffix}", database.display())).exists(),
            "read-only rejection must not leave sidecar {suffix}",
        );
    }
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
const CANDIDATE_LEASE_HOLDER_ENV: &str = "AGENTURM_C10_CANDIDATE_LEASE_HOLDER";

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn c10_candidate_lease_holder_child() {
    let Ok(path) = std::env::var(CANDIDATE_LEASE_HOLDER_ENV) else {
        return;
    };
    let candidate = SyntheticCandidateFixture::open_existing_disk(Path::new(&path))
        .expect("child acquires validated compact candidate");
    println!("ready");
    std::io::stdout().flush().expect("flush child readiness");
    let mut input = std::io::stdin().lock();
    let mut byte = [0];
    let _ = input.read(&mut byte).expect("wait for parent release");
    drop(candidate);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn c10_candidate_lease_conflict_release_and_reclaim_survive_reopen() {
    let root = temp_directory();
    let database = root.join("leased-compact.sqlite");
    drop(
        SyntheticCandidateFixture::create_new_disk(&database)
            .expect("create disk compact candidate"),
    );

    let mut child = Command::new(std::env::current_exe().expect("test executable"))
        .arg("--exact")
        .arg("v2_candidate::c10_disk::c10_candidate_lease_holder_child")
        .arg("--nocapture")
        .env(CANDIDATE_LEASE_HOLDER_ENV, &database)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn independent candidate lease holder");
    let mut child_stdout = BufReader::new(child.stdout.take().expect("child stdout"));
    let mut readiness = String::new();
    loop {
        readiness.clear();
        let bytes = child_stdout
            .read_line(&mut readiness)
            .expect("read child readiness");
        if bytes == 0 || readiness.trim() == "ready" {
            break;
        }
    }
    assert_eq!(
        readiness.trim(),
        "ready",
        "child failed to retain candidate lease"
    );

    assert!(matches!(
        SyntheticCandidateFixture::open_existing_disk(&database),
        Err(CandidateError::WriterLease(_))
    ));
    drop(child.stdin.take());
    assert!(child.wait().expect("wait for lease holder").success());
    drop(child_stdout);

    let mut reclaimed = SyntheticCandidateFixture::open_existing_disk(&database)
        .expect("reclaim released candidate lease");
    let request = ObservationBatch {
        request_id: "c10-lease-reclaim-request".to_owned(),
        source_id: "fixture.c10-lease-reclaim".to_owned(),
        expected_cursor: None,
        next_cursor: "c10-lease-reclaim-cursor".to_owned(),
        observations: vec![StoredObservation {
            event_id: "c10-lease-reclaim-event".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-c10-lease-reclaim".to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 7 * USAGE_DAY_NS,
            kind: ObservationKind::Activity {
                category: "lease reclaim".to_owned(),
            },
        }],
    };
    reclaimed
        .admit_batch(&request)
        .expect("write after lease reclaim");
    assert_eq!(
        reclaimed
            .query_observations(&ObservationQuery::latest(10))
            .expect("read after lease reclaim")
            .observations
            .len(),
        1
    );
    drop(reclaimed);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

fn temp_directory() -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let path = Path::new("/tmp/opencode").join(format!(
        "agenturm-c10-disk-test-{}-{nonce}",
        std::process::id()
    ));
    create_private_dir(&path);
    path
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn v2_d03_fresh_v4_admission_archive_exact_read_and_integrity() {
    let root = temp_directory();
    let database = root.join("explicit-compact-v4.sqlite");
    let expected_capabilities = [
        CompactCapability::BatchAdmission,
        CompactCapability::ObservationHistory,
        CompactCapability::TurnHistory,
        CompactCapability::WorkerHistory,
        CompactCapability::SessionRoster,
        CompactCapability::UsageProjection,
        CompactCapability::TelemetryAdmission,
        CompactCapability::PushExport,
        CompactCapability::EvidenceBlocks,
        CompactCapability::WorkSummaries,
        CompactCapability::ExactEvidenceLocators,
    ];
    let expected_locator_objects = [
        "agenturm_v4_observation_locators",
        "agenturm_v4_observation_locators_by_sequence",
        "agenturm_v4_locator_manifest",
    ];

    let mut compact = CompactStore::create_fresh_v4(&database)
        .expect("explicitly create fresh compact format v4");
    assert_eq!(compact.format_contract_version, 4);
    assert_eq!(compact.available_capabilities(), &expected_capabilities);
    compact
        .require_capability(CompactCapability::ExactEvidenceLocators)
        .expect("format v4 admits the D03 exact-evidence-locator capability");
    let make_observation = |revision, observed_at_unix_ns| StoredObservation {
        event_id: "fixture.event".to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some("fixture.session".to_owned()),
            worker_id: Some("fixture.worker".to_owned()),
            turn_id: Some("fixture.turn".to_owned()),
            operation_id: Some("fixture.operation".to_owned()),
        },
        observed_at_unix_ns,
        kind: ObservationKind::Activity {
            category: "fixture".to_owned(),
        },
    };
    let first = ObservationBatch::new_deterministic(
        "fixture.d03",
        None,
        "cursor-1",
        vec![make_observation(1, 10)],
    )
    .expect("build first admitted v4 event");
    let first_sequence = match compact.admit_batch(&first).expect("admit first v4 event") {
        AdmissionOutcome::Committed { sequence, .. } => sequence.get() as u64,
        AdmissionOutcome::Replay { .. } => panic!("fresh fixture must admit new event"),
    };
    let correction = ObservationBatch::new_deterministic(
        "fixture.d03",
        Some("cursor-1".to_owned()),
        "cursor-2",
        vec![make_observation(2, 20)],
    )
    .expect("build v4 correction");
    let correction_sequence = match compact
        .admit_batch(&correction)
        .expect("admit v4 correction")
    {
        AdmissionOutcome::Committed { sequence, .. } => sequence.get() as u64,
        AdmissionOutcome::Replay { .. } => panic!("fresh correction must be admitted"),
    };
    let source_key = crate::v2_identity::lookup_source(&compact.connection, "fixture.d03")
        .expect("resolve fixture source")
        .expect("source key was admitted")
        .sql_value();
    let transaction = compact
        .connection
        .unchecked_transaction()
        .expect("begin pinned exact revision reads");
    let prior = crate::evidence_locator::latest_locator_in(
        &transaction,
        source_key,
        Some("fixture.session"),
        "fixture.event",
        first_sequence,
        Some("fixture.worker"),
        Some("fixture.turn"),
    )
    .expect("resolve prior receipt watermark")
    .expect("revision one is visible at first receipt");
    let current = crate::evidence_locator::latest_locator_in(
        &transaction,
        source_key,
        Some("fixture.session"),
        "fixture.event",
        correction_sequence,
        Some("fixture.worker"),
        Some("fixture.turn"),
    )
    .expect("resolve correction receipt watermark")
    .expect("revision two is visible at correction receipt");
    assert_eq!(prior.revision, 1);
    assert_eq!(current.revision, 2);
    transaction
        .commit()
        .expect("finish pinned exact revision reads");
    let scope = crate::ContentGrantScope::new(
        ExtensionId::parse("fixture.d03").expect("valid synthetic source"),
        crate::ContentKind::CodexUserText,
        [0x35; 32],
    );
    let grant = compact
        .grant_evidence_content(&scope)
        .expect("grant exact v4 source content");
    let mut access_domain = String::new();
    for byte in grant.binding_fingerprint() {
        access_domain.push_str(&format!("{byte:02x}"));
    }
    let owner = EvidenceOwner::new(
        "fixture.d03",
        Some("fixture.session".to_owned()),
        access_domain,
    )
    .expect("construct exact v4 evidence owner");
    let oversized_archive = std::iter::repeat_with(|| super::EvidenceArchiveInputV4 {
        owner: owner.clone(),
        locator: current.clone(),
        payload: Vec::new(),
    })
    .take(crate::evidence_blocks::MAX_ARCHIVE_INPUT_RECORDS + 1)
    .collect::<Vec<_>>();
    let oversized_result =
        compact.archive_v4_evidence_records(&scope, &grant, &oversized_archive, 29);
    assert!(
        matches!(oversized_result, Err(StoreError::CompactStore(message)) if message.contains("limit is 4096")),
        "v4 archive facade enforces D02's bound before processing inputs"
    );
    let duplicate_archive = compact.archive_v4_evidence_records(
        &scope,
        &grant,
        &[
            super::EvidenceArchiveInputV4 {
                owner: owner.clone(),
                locator: current.clone(),
                payload: b"first duplicate evidence".to_vec(),
            },
            super::EvidenceArchiveInputV4 {
                owner: owner.clone(),
                locator: current.clone(),
                payload: b"second duplicate evidence".to_vec(),
            },
        ],
        29,
    );
    assert!(
        duplicate_archive.is_err(),
        "a repeated locator cannot acquire two block slots"
    );
    let blocks_after_rollback: i64 = compact
        .connection
        .query_row("SELECT COUNT(*) FROM agenturm_evidence_blocks", [], |row| {
            row.get(0)
        })
        .expect("count blocks after rejected duplicate archive");
    let hot_after_rollback: String = compact
        .connection
        .query_row(
            "SELECT state FROM agenturm_v4_observation_locators
             WHERE event_id = 'fixture.event' AND revision = 2",
            [],
            |row| row.get(0),
        )
        .expect("read locator state after rejected duplicate archive");
    assert_eq!(blocks_after_rollback, 0);
    assert_eq!(hot_after_rollback, "hot");
    let archived = compact
        .archive_v4_evidence_records(
            &scope,
            &grant,
            &[
                super::EvidenceArchiveInputV4 {
                    owner: owner.clone(),
                    locator: prior,
                    payload: b"prior exact v4 evidence payload".to_vec(),
                },
                super::EvidenceArchiveInputV4 {
                    owner: owner.clone(),
                    locator: current,
                    payload: b"exact v4 evidence payload".to_vec(),
                },
            ],
            30,
        )
        .expect("archive v4 payload and update its exact locator");
    assert_eq!(archived.archived_records, 2);
    let authorized_sessions = ["fixture.session".to_owned()].into_iter().collect();
    let exact_block: (i64, Vec<u8>) = compact
        .connection
        .query_row(
            "SELECT block_id, frame FROM agenturm_evidence_blocks",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read exact fixture block frame");
    let corrupt_frame: Vec<u8> = vec![0; exact_block.1.len()];
    compact
        .connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET frame = ?1 WHERE block_id = ?2",
            rusqlite::params![corrupt_frame, exact_block.0],
        )
        .expect("corrupt the frame to prove scope checks run first");
    let denied = compact.read_archived_evidence_revision_v4(
        &scope,
        &grant,
        &owner,
        &authorized_sessions,
        "fixture.event",
        Some("different.worker"),
        Some("fixture.turn"),
        None,
    );
    assert!(
        matches!(denied, Err(StoreError::CompactStore(message)) if message.contains("scope")),
        "wrong worker is rejected before the deliberately corrupt frame is decoded"
    );
    compact
        .connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET frame = ?1 WHERE block_id = ?2",
            rusqlite::params![exact_block.1, exact_block.0],
        )
        .expect("restore the exact frame after pre-decode authorization check");
    let prior_read = compact
        .read_archived_evidence_revision_v4(
            &scope,
            &grant,
            &owner,
            &authorized_sessions,
            "fixture.event",
            Some("fixture.worker"),
            Some("fixture.turn"),
            Some(agenturm_kernel::ReadSnapshot::from(first_sequence)),
        )
        .expect("read exact archived v4 revision at prior receipt");
    match prior_read {
        super::ExactEvidenceReadV4::Archived(envelope) => {
            assert_eq!(envelope.revision, 1);
            assert_eq!(envelope.payload, b"prior exact v4 evidence payload");
        }
        super::ExactEvidenceReadV4::Unavailable | super::ExactEvidenceReadV4::Stale => {
            panic!("prior receipt watermark must resolve archived revision one")
        }
    }
    let read = compact
        .read_archived_evidence_revision_v4(
            &scope,
            &grant,
            &owner,
            &authorized_sessions,
            "fixture.event",
            Some("fixture.worker"),
            Some("fixture.turn"),
            Some(agenturm_kernel::ReadSnapshot::from(correction_sequence)),
        )
        .expect("read exact archived v4 revision");
    match read {
        super::ExactEvidenceReadV4::Archived(envelope) => {
            assert_eq!(envelope.revision, 2);
            assert_eq!(envelope.payload, b"exact v4 evidence payload");
        }
        super::ExactEvidenceReadV4::Unavailable | super::ExactEvidenceReadV4::Stale => {
            panic!("latest admitted revision should resolve to archived evidence")
        }
    }
    compact
        .check_integrity()
        .expect("archived v4 passes schema, structural and logical integrity");

    let inventory =
        super::schema_object_inventory(&compact.connection).expect("read exact v4 inventory");
    assert_eq!(
        inventory,
        super::expected_schema_object_inventory_for_format(4)
            .expect("format-v4 reference inventory")
    );
    for object in expected_locator_objects {
        assert!(
            inventory.keys().any(|(_, name)| name == object),
            "format v4 contains exact D03 object {object}"
        );
    }

    let checkpoint: (i64, i64, i64) = compact
        .connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("checkpoint the v4 fixture before reopening");
    assert_eq!(checkpoint.0, 0, "the v4 fixture checkpoint must complete");
    drop(compact);

    let reopened = CompactStore::open_existing(&database).expect("reopen exact v4 file");
    assert_eq!(reopened.format_contract_version, 4);
    assert_eq!(reopened.available_capabilities(), &expected_capabilities);
    reopened
        .require_capability(CompactCapability::ExactEvidenceLocators)
        .expect("reopened format v4 retains the D03 capability");
    assert_eq!(
        super::schema_object_inventory(&reopened.connection).expect("reopened v4 inventory"),
        super::expected_schema_object_inventory_for_format(4)
            .expect("format-v4 reference inventory")
    );
    reopened
        .check_integrity()
        .expect("reopened v4 keeps logical integrity validation");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_store_v1_v2_v3_inventories_stay_unchanged_and_reject_v4_objects() {
    let root = temp_directory();
    let locator_objects = [
        "agenturm_v4_observation_locators",
        "agenturm_v4_observation_locators_by_sequence",
        "agenturm_v4_locator_manifest",
    ];
    let v1_capabilities = [
        CompactCapability::BatchAdmission,
        CompactCapability::ObservationHistory,
        CompactCapability::TurnHistory,
        CompactCapability::WorkerHistory,
        CompactCapability::SessionRoster,
        CompactCapability::UsageProjection,
    ];
    let v2_capabilities = [
        CompactCapability::BatchAdmission,
        CompactCapability::ObservationHistory,
        CompactCapability::TurnHistory,
        CompactCapability::WorkerHistory,
        CompactCapability::SessionRoster,
        CompactCapability::UsageProjection,
        CompactCapability::TelemetryAdmission,
        CompactCapability::PushExport,
    ];
    let v3_capabilities = [
        CompactCapability::BatchAdmission,
        CompactCapability::ObservationHistory,
        CompactCapability::TurnHistory,
        CompactCapability::WorkerHistory,
        CompactCapability::SessionRoster,
        CompactCapability::UsageProjection,
        CompactCapability::TelemetryAdmission,
        CompactCapability::PushExport,
        CompactCapability::EvidenceBlocks,
        CompactCapability::WorkSummaries,
    ];

    let v1_path = root.join("compat-v1.sqlite");
    let v1 = CompactStore::create_fresh(&v1_path).expect("create v1 compatibility fixture");
    v1.connection
        .execute_batch(
            "DROP TABLE agenturm_telemetry_payloads;
             UPDATE agenturm_store_meta
             SET value = '1'
             WHERE key = 'storage_format_version';",
        )
        .expect("restore the exact format-v1 inventory");
    let v1_inventory = super::schema_object_inventory(&v1.connection).expect("v1 inventory");
    assert_eq!(
        v1_inventory,
        super::expected_schema_object_inventory_for_format(1).expect("v1 reference inventory")
    );
    for object in locator_objects {
        assert!(
            !v1_inventory.keys().any(|(_, name)| name == object),
            "format v1 does not contain format-v4 object {object}"
        );
    }
    drop(v1);
    let v1 = CompactStore::open_existing(&v1_path).expect("reopen unchanged format v1");
    assert_eq!(v1.format_contract_version, 1);
    assert_eq!(v1.available_capabilities(), &v1_capabilities);
    assert!(matches!(
        v1.require_capability(CompactCapability::ExactEvidenceLocators),
        Err(StoreError::UnsupportedCompactCapability(_))
    ));
    drop(v1);

    let v2_path = root.join("compat-v2.sqlite");
    let v2 = CompactStore::create_fresh(&v2_path).expect("create existing format-v2 fixture");
    assert_eq!(v2.format_contract_version, 2);
    assert_eq!(v2.available_capabilities(), &v2_capabilities);
    let v2_inventory = super::schema_object_inventory(&v2.connection).expect("v2 inventory");
    assert_eq!(
        v2_inventory,
        super::expected_schema_object_inventory_for_format(2).expect("v2 reference inventory")
    );
    for object in locator_objects {
        assert!(
            !v2_inventory.keys().any(|(_, name)| name == object),
            "format v2 does not contain format-v4 object {object}"
        );
    }
    assert!(matches!(
        v2.require_capability(CompactCapability::ExactEvidenceLocators),
        Err(StoreError::UnsupportedCompactCapability(_))
    ));
    drop(v2);

    let v3_path = root.join("compat-v3.sqlite");
    let v3 = CompactStore::create_fresh_v3(&v3_path).expect("create existing format-v3 fixture");
    assert_eq!(v3.format_contract_version, 3);
    assert_eq!(v3.available_capabilities(), &v3_capabilities);
    let v3_inventory = super::schema_object_inventory(&v3.connection).expect("v3 inventory");
    assert_eq!(
        v3_inventory,
        super::expected_schema_object_inventory_for_format(3).expect("v3 reference inventory")
    );
    assert!(matches!(
        v3.require_capability(CompactCapability::ExactEvidenceLocators),
        Err(StoreError::UnsupportedCompactCapability(_))
    ));
    for object in locator_objects {
        assert!(
            !v3_inventory.keys().any(|(_, name)| name == object),
            "format v3 does not contain format-v4 object {object}"
        );
    }

    // Copy the exact definitions installed by the v4 constructor into this v3
    // fixture. Its existing format marker must not silently accept the wider
    // inventory, and opening it must remain read-only on failure.
    let v4_path = root.join("compat-v4-source.sqlite");
    let v4 = CompactStore::create_fresh_v4(&v4_path).expect("create source format-v4 fixture");
    for object in [
        "agenturm_v4_observation_locators",
        "agenturm_v4_locator_manifest",
        "agenturm_v4_observation_locators_by_sequence",
    ] {
        let definition: String = v4
            .connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name = ?1",
                [object],
                |row| row.get(0),
            )
            .unwrap_or_else(|error| panic!("read exact v4 schema object {object}: {error}"));
        v3.connection
            .execute_batch(&definition)
            .unwrap_or_else(|error| panic!("install exact v4 schema object {object}: {error}"));
    }
    let checkpoint: (i64, i64, i64) = v4
        .connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("checkpoint v4 source before v3 create attempt");
    assert_eq!(checkpoint.0, 0, "the v4 source checkpoint must complete");
    let checkpoint: (i64, i64, i64) = v3
        .connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("checkpoint v3 fixture with injected v4 objects");
    assert_eq!(checkpoint.0, 0, "the v3 fixture checkpoint must complete");
    drop(v3);
    drop(v4);

    let v3_before_rejected_open = fs::read(&v3_path).expect("read v3 bytes before rejected open");
    assert!(
        CompactStore::create_fresh_v3(&v3_path).is_err(),
        "the fresh-only v3 constructor refuses a file carrying exact v4 objects"
    );
    assert_eq!(
        fs::read(&v3_path).expect("read v3 bytes after fresh-only refusal"),
        v3_before_rejected_open,
        "the fresh-only v3 constructor does not modify the file"
    );
    assert!(
        CompactStore::open_existing(&v3_path).is_err(),
        "format v3 rejects the exact format-v4 object inventory"
    );
    assert_eq!(
        fs::read(&v3_path).expect("read v3 bytes after rejected open"),
        v3_before_rejected_open,
        "rejecting D03 objects does not modify the v3 file"
    );

    let v4_before_v3_create = fs::read(&v4_path).expect("read v4 bytes before v3 create attempt");
    assert!(
        CompactStore::create_fresh_v3(&v4_path).is_err(),
        "the fresh-only v3 constructor refuses an existing v4 file"
    );
    assert_eq!(
        fs::read(&v4_path).expect("read v4 bytes after v3 create attempt"),
        v4_before_v3_create,
        "the v3 constructor does not modify the existing v4 file"
    );
    let reopened_v4 =
        CompactStore::open_existing(&v4_path).expect("v4 remains openable after v3 refusal");
    assert_eq!(reopened_v4.format_contract_version, 4);
    assert_eq!(
        reopened_v4.available_capabilities().last(),
        Some(&CompactCapability::ExactEvidenceLocators)
    );
    drop(reopened_v4);

    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_store_fresh_v3_has_exact_inventory_and_logical_integrity_path() {
    let root = temp_directory();
    let database = root.join("explicit-compact-v3.sqlite");
    let compact = CompactStore::create_fresh_v3(&database)
        .expect("explicitly create fresh compact format v3");

    assert_eq!(compact.format_contract_version, 3);
    compact
        .require_capability(CompactCapability::EvidenceBlocks)
        .expect("D02 has an authorized CompactStore facade");
    compact
        .require_capability(CompactCapability::WorkSummaries)
        .expect("integrated E05 work summaries are advertised on format v3");
    for capability in [
        CompactCapability::ReplayIndex,
        CompactCapability::UsageRollups,
        CompactCapability::HostRollups,
    ] {
        assert!(matches!(
            compact.require_capability(capability),
            Err(StoreError::UnsupportedCompactCapability(_))
        ));
    }
    compact
        .check_integrity()
        .expect("fresh v3 passes schema, structural and logical integrity");

    let tables: i64 = compact
        .connection
        .query_row(
            "SELECT count(*) FROM sqlite_schema
          WHERE type = 'table' AND name IN (
            'agenturm_evidence_blocks',
            'agenturm_v3_replay_blocks',
            'agenturm_v3_replay_overflow',
            'agenturm_v3_replay_manifest',
            'agenturm_work_summaries',
            'agenturm_e06_usage_rollups',
            'agenturm_e06_host_rollups'
          )",
            [],
            |row| row.get(0),
        )
        .expect("count v3-only tables");
    assert_eq!(tables, 7);
    drop(compact);

    let reopened = CompactStore::open_existing(&database).expect("reopen exact v3 file");
    reopened
        .check_integrity()
        .expect("reopened v3 keeps logical integrity validation");
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_d02_facade_binds_archive_and_read_to_current_grant() {
    let root = temp_directory();
    let database = root.join("compact-v3-evidence.sqlite");
    let mut compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    let scope = crate::ContentGrantScope::new(
        ExtensionId::parse("fixture.d02").expect("valid synthetic source"),
        crate::ContentKind::CodexUserText,
        [0x5a; 32],
    );
    let grant = compact
        .grant_evidence_content(&scope)
        .expect("grant exact D02 source content");
    assert!(
        format!("{grant:?}").contains("[REDACTED]"),
        "compact grant Debug never exposes its nonce"
    );
    let mut access_domain = String::new();
    for byte in grant.binding_fingerprint() {
        access_domain.push_str(&format!("{byte:02x}"));
    }
    let owner = EvidenceOwner::new("fixture.d02", Some("session-d02".to_owned()), access_domain)
        .expect("valid exact D02 owner");
    let sibling_owner = EvidenceOwner::new(
        "fixture.d02",
        Some("session-d02-sibling".to_owned()),
        owner.access_domain().to_owned(),
    )
    .expect("valid admitted sibling owner");
    let (before_owner_snapshot, _) =
        crate::v2_projections::resolve_snapshot(&compact.connection, None)
            .expect("resolve snapshot before either owner is admitted");
    let admitted = ObservationBatch::new_deterministic(
        "fixture.d02",
        None,
        "cursor-d02",
        vec![
            StoredObservation {
                event_id: "event-d02".to_owned(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-d02".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 42,
                kind: ObservationKind::Activity {
                    category: "synthetic".to_owned(),
                },
            },
            StoredObservation {
                event_id: "event-d02-sibling".to_owned(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-d02-sibling".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 43,
                kind: ObservationKind::Activity {
                    category: "synthetic".to_owned(),
                },
            },
        ],
    )
    .expect("construct synthetic admitted owner history");
    compact
        .admit_batch(&admitted)
        .expect("admit exact source/session owner");
    let (owner_snapshot, _) = crate::v2_projections::resolve_snapshot(&compact.connection, None)
        .expect("resolve snapshot after exact owner admission");
    let record = EvidenceRecord::new(owner.clone(), 42, b"synthetic authorized evidence".to_vec());
    let report = compact
        .archive_evidence_records(
            &scope,
            &grant,
            &[
                record,
                EvidenceRecord::new(
                    sibling_owner.clone(),
                    43,
                    b"synthetic sibling evidence".to_vec(),
                ),
            ],
            99,
        )
        .expect("archive evidence under current grant");
    assert_eq!(report.archived_records, 2);
    assert_eq!(report.stored_blocks, 2);

    let blocks = compact
        .read_evidence_blocks(
            &scope,
            &grant,
            &owner,
            &std::collections::BTreeSet::from(["session-d02".to_owned()]),
            1,
            Some(owner_snapshot),
        )
        .expect("read under the same current grant and a stable snapshot fence");
    assert_eq!(blocks.len(), 1);
    assert_eq!(
        blocks[0].records,
        vec![b"synthetic authorized evidence".to_vec()]
    );
    let accounting = compact
        .evidence_size_accounting(
            &scope,
            &grant,
            &owner,
            &std::collections::BTreeSet::from(["session-d02".to_owned()]),
        )
        .expect("report exact-owner evidence storage accounting");
    assert_eq!(accounting.block_count, 1);
    assert_eq!(accounting.record_count, 1);
    assert_eq!(
        accounting.actual_stored_bytes, blocks[0].stored_frame_bytes as u64,
        "status uses actual SQLite BLOB length"
    );
    assert!(
        matches!(
            compact.read_evidence_blocks(
                &scope,
                &grant,
                &sibling_owner,
                &std::collections::BTreeSet::from(["session-d02".to_owned()]),
                1,
                None,
            ),
            Err(StoreError::Invalid(_))
        ),
        "an admitted sibling session remains outside the authorized query"
    );
    assert!(
        matches!(
            compact.read_evidence_blocks(
                &scope,
                &grant,
                &owner,
                &std::collections::BTreeSet::from(["session-d02".to_owned()]),
                1,
                Some(before_owner_snapshot),
            ),
            Err(StoreError::Invalid(_))
        ),
        "a valid older snapshot cannot authorize an owner admitted afterward"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let wal_path = PathBuf::from(format!("{}-wal", database.display()));
        assert!(wal_path.exists(), "private evidence remains in the WAL");
        fs::set_permissions(&wal_path, fs::Permissions::from_mode(0o644))
            .expect("make only the synthetic WAL permissive");
        assert!(
            compact
                .read_evidence_blocks(
                    &scope,
                    &grant,
                    &owner,
                    &std::collections::BTreeSet::from(["session-d02".to_owned()]),
                    1,
                    None,
                )
                .is_err(),
            "permissive WAL sidecar blocks private evidence reads"
        );
        fs::set_permissions(&wal_path, fs::Permissions::from_mode(0o600))
            .expect("restore the synthetic WAL's private mode");
    }

    let other_source = EvidenceOwner::new(
        "fixture.other",
        Some("session-d02".to_owned()),
        owner.access_domain().to_owned(),
    )
    .expect("valid foreign synthetic owner");
    assert!(matches!(
        compact.archive_evidence_records(
            &scope,
            &grant,
            &[EvidenceRecord::new(
                other_source.clone(),
                43,
                b"denied".to_vec()
            )],
            100,
        ),
        Err(StoreError::Invalid(_))
    ));
    let unadmitted_session = EvidenceOwner::new(
        "fixture.d02",
        Some("never-admitted-session".to_owned()),
        owner.access_domain().to_owned(),
    )
    .expect("valid but unadmitted synthetic owner");
    assert!(matches!(
        compact.archive_evidence_records(
            &scope,
            &grant,
            &[EvidenceRecord::new(
                unadmitted_session,
                44,
                b"denied".to_vec()
            )],
            101,
        ),
        Err(StoreError::Invalid(_))
    ));

    let wrong_scope =
        crate::ContentGrantScope::new(scope.source_id().clone(), scope.kind(), [0x6b; 32]);
    assert!(
        compact
            .read_evidence_blocks(
                &wrong_scope,
                &grant,
                &owner,
                &std::collections::BTreeSet::from(["session-d02".to_owned()]),
                1,
                None,
            )
            .is_err()
    );

    compact
        .revoke_evidence_content(&scope)
        .expect("revoke exact D02 grant");
    assert!(
        compact
            .read_evidence_blocks(
                &scope,
                &grant,
                &owner,
                &std::collections::BTreeSet::from(["session-d02".to_owned()]),
                1,
                None,
            )
            .is_err()
    );
    let renewed_grant = compact
        .grant_evidence_content(&scope)
        .expect("regrant exact D02 scope");
    assert!(
        compact
            .read_evidence_blocks(
                &scope,
                &grant,
                &owner,
                &std::collections::BTreeSet::from(["session-d02".to_owned()]),
                1,
                None,
            )
            .is_err()
    );
    assert!(
        compact
            .read_evidence_blocks(
                &scope,
                &renewed_grant,
                &owner,
                &std::collections::BTreeSet::from(["session-d02".to_owned()]),
                1,
                None,
            )
            .is_err(),
        "a fresh grant binding does not silently rebind an old evidence block"
    );
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_integrity_rejects_corrupt_d02_evidence_frames() {
    let root = temp_directory();
    let database = root.join("compact-v3-evidence-integrity.sqlite");
    let mut compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    let scope = crate::ContentGrantScope::new(
        ExtensionId::parse("fixture.d02-integrity").expect("valid synthetic source"),
        crate::ContentKind::CodexUserText,
        [0x4c; 32],
    );
    let grant = compact
        .grant_evidence_content(&scope)
        .expect("grant exact D02 source content");
    let access_domain: String = grant
        .binding_fingerprint()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let owner = EvidenceOwner::new(
        "fixture.d02-integrity",
        Some("session-integrity".to_owned()),
        access_domain,
    )
    .expect("valid exact D02 owner");
    let batch = ObservationBatch::new_deterministic(
        "fixture.d02-integrity",
        None,
        "cursor-integrity",
        vec![StoredObservation {
            event_id: "event-d02-integrity".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-integrity".to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 42,
            kind: ObservationKind::Activity {
                category: "synthetic".to_owned(),
            },
        }],
    )
    .expect("construct synthetic admitted owner history");
    compact
        .admit_batch(&batch)
        .expect("admit exact source/session owner");
    // Store more blocks than one 64-block integrity scan page so the test
    // proves keyset pagination reaches every stored frame.
    for index in 0..65 {
        let report = compact
            .archive_evidence_records(
                &scope,
                &grant,
                &[EvidenceRecord::new(
                    owner.clone(),
                    42,
                    format!("synthetic integrity evidence {index}").into_bytes(),
                )],
                99,
            )
            .expect("archive evidence under current grant");
        assert_eq!(report.stored_blocks, 1);
    }
    compact
        .check_integrity()
        .expect("untampered v3 evidence blocks pass integrity");

    let (block_id, original_frame, original_header_digest): (i64, Vec<u8>, Vec<u8>) = compact
        .connection
        .query_row(
            "SELECT block_id, frame, header_digest FROM agenturm_evidence_blocks
             ORDER BY block_id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read stored evidence frame metadata");
    assert_eq!(
        block_id, 65,
        "corrupted block lies beyond the first scan page"
    );
    compact
        .connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET frame = ?1 WHERE block_id = ?2",
            rusqlite::params![vec![0u8; original_frame.len()], block_id],
        )
        .expect("corrupt stored evidence frame bytes");
    let error = compact
        .check_integrity()
        .expect_err("corrupt D02 evidence frame fails v3 integrity");
    assert!(
        matches!(error, StoreError::CompactStore(_))
            && error.to_string().contains("invalid evidence block"),
        "unexpected integrity error: {error}"
    );
    compact
        .connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET frame = ?1 WHERE block_id = ?2",
            rusqlite::params![original_frame, block_id],
        )
        .expect("restore original evidence frame");
    compact
        .check_integrity()
        .expect("restored evidence frame passes integrity");

    compact
        .connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET header_digest = zeroblob(32)
             WHERE block_id = ?1",
            [block_id],
        )
        .expect("corrupt stored evidence header digest");
    let error = compact
        .check_integrity()
        .expect_err("mismatched D02 header digest fails v3 integrity");
    assert!(
        matches!(error, StoreError::CompactStore(_))
            && error.to_string().contains("metadata digest"),
        "unexpected integrity error: {error}"
    );
    compact
        .connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET header_digest = ?1 WHERE block_id = ?2",
            rusqlite::params![original_header_digest, block_id],
        )
        .expect("restore original evidence header digest");
    compact
        .check_integrity()
        .expect("restored evidence header passes integrity");
    drop(compact);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_work_summary_query_requires_authorized_exact_snapshot() {
    let root = temp_directory();
    let database = root.join("compact-v3-work-summary.sqlite");
    let compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    let source = ExtensionId::parse("fixture.e05").expect("valid synthetic source");
    let query = crate::WorkSummaryQuery {
        source_id: source.clone(),
        session_id: "session-e05".to_owned(),
        worker_id: None,
        turn_id: None,
    };
    let (snapshot, _) = crate::v2_projections::resolve_snapshot(&compact.connection, None)
        .expect("resolve current synthetic snapshot");
    let allowed_sources = std::collections::BTreeSet::from([source.clone()]);
    let page = compact
        .query_work_summaries(&query, &allowed_sources, snapshot)
        .expect("query exact allowed source at pinned snapshot");
    assert!(page.summaries.is_empty());
    assert_eq!(page.snapshot, snapshot);

    assert!(matches!(
        compact.query_work_summaries(&query, &std::collections::BTreeSet::new(), snapshot),
        Err(StoreError::Invalid(_))
    ));

    drop(compact);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_work_summary_updates_validate_provenance_and_rollback_as_a_batch() {
    use agenturm_kernel::work_summary::{
        ActionResult, ActionSummary, CoverageState, EvidenceCoverage, FactRef, SourceSessionKey,
        SourceSessionSummary, SummaryValue, WORK_SUMMARY_CONTRACT_VERSION, WorkActionKind,
        WorkSummary, WorkSummaryScope,
    };

    let root = temp_directory();
    let database = root.join("compact-v3-work-summary-write.sqlite");
    let mut compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    let source = ExtensionId::parse("fixture.e05").expect("valid synthetic source");
    let session_id = "session-e05";
    let batch = ObservationBatch::new_deterministic(
        source.as_str(),
        None,
        "cursor-e05",
        vec![StoredObservation {
            event_id: "event-e05".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(session_id.to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 55,
            kind: ObservationKind::Activity {
                category: "synthetic".to_owned(),
            },
        }],
    )
    .expect("construct synthetic admitted fact");
    compact.admit_batch(&batch).expect("admit synthetic fact");
    let (snapshot, watermark) = crate::v2_projections::resolve_snapshot(&compact.connection, None)
        .expect("resolve exact summary snapshot");
    let fact = FactRef {
        source_id: source.clone(),
        session_id: Some(session_id.to_owned()),
        worker_id: None,
        turn_id: None,
        operation_id: None,
        event_id: "event-e05".to_owned(),
        revision: 0,
        observed_at_unix_ns: Some(55),
        snapshot_id: Some(snapshot),
    };
    let summary = WorkSummary {
        contract_version: WORK_SUMMARY_CONTRACT_VERSION,
        scope: WorkSummaryScope {
            source_session: SourceSessionKey {
                source_id: source.clone(),
                session_id: session_id.to_owned(),
            },
            turn_worker: None,
            snapshot_id: Some(snapshot),
        },
        task: SummaryValue::Unknown,
        source_session: SourceSessionSummary {
            recorded_state: SummaryValue::Unknown,
            relationship: SummaryValue::Unknown,
            updated_at_unix_ns: None,
        },
        turn_worker: SummaryValue::Unknown,
        latest_action: SummaryValue::Known(ActionSummary {
            kind: WorkActionKind::Command,
            result: ActionResult::Recorded,
            label: "synthetic action".to_owned(),
            fact: fact.clone(),
        }),
        pending_request: SummaryValue::Unknown,
        reported_changes: SummaryValue::Unknown,
        verification: SummaryValue::Unknown,
        outcome: SummaryValue::Unknown,
        usage: SummaryValue::Unknown,
        evidence_refs: vec![fact],
        evidence_coverage: EvidenceCoverage {
            state: CoverageState::Complete,
            page_truncated: false,
            collection_truncated: false,
            retained_observations: Some(1),
            receipt_sequence: Some(u64::try_from(watermark).expect("nonnegative watermark")),
            snapshot_id: Some(snapshot),
            reasons: Vec::new(),
        },
    };
    let mut invalid_summary = summary.clone();
    if let SummaryValue::Known(action) = &mut invalid_summary.latest_action {
        action.fact.revision = 1;
    }
    invalid_summary.evidence_refs[0].revision = 1;
    let updates = [
        crate::WorkSummaryUpdate::Upsert(summary.clone()),
        crate::WorkSummaryUpdate::Upsert(invalid_summary),
    ];
    assert!(compact.apply_work_summary_updates(&updates).is_err());
    let query = crate::WorkSummaryQuery {
        source_id: source.clone(),
        session_id: session_id.to_owned(),
        worker_id: None,
        turn_id: None,
    };
    let allowed_sources = std::collections::BTreeSet::from([source]);
    let page = compact
        .query_work_summaries(&query, &allowed_sources, snapshot)
        .expect("query after rejected batch");
    assert!(
        page.summaries.is_empty(),
        "the valid first update rolled back with the invalid second update"
    );

    compact
        .apply_work_summary_updates(&[crate::WorkSummaryUpdate::Upsert(summary)])
        .expect("store provenance-verified summary");
    let page = compact
        .query_work_summaries(&query, &allowed_sources, snapshot)
        .expect("read exact pinned summary");
    assert_eq!(page.summaries.len(), 1);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn v2_d03_v4_retired_admission_uses_replay_index_integrity() {
    let root = temp_directory();
    let database = root.join("compact-v4-retired-integrity.sqlite");
    let mut compact = CompactStore::create_fresh_v4(&database).expect("create fresh compact v4");
    compact
        .connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 2 WHERE singleton = 1",
            [],
        )
        .expect("set synthetic cutoff to retire timestamp-one records");
    let batch = ObservationBatch::new_deterministic(
        "fixture.v4-retired",
        None,
        "cursor-1",
        vec![StoredObservation {
            event_id: "retired-event".to_owned(),
            revision: 3,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-v4-retired".to_owned()),
                worker_id: Some("worker-v4".to_owned()),
                turn_id: Some("turn-v4".to_owned()),
                operation_id: None,
            },
            observed_at_unix_ns: 1,
            kind: ObservationKind::Activity {
                category: "synthetic".to_owned(),
            },
        }],
    )
    .expect("build retired v4 observation");
    compact
        .admit_batch(&batch)
        .expect("admit expired observation into replay index and locator ledger");
    let state: String = compact
        .connection
        .query_row(
            "SELECT state FROM agenturm_v4_observation_locators
             WHERE event_id = 'retired-event' AND revision = 3",
            [],
            |row| row.get(0),
        )
        .expect("read retired v4 locator state");
    assert_eq!(state, "retired");
    compact
        .check_integrity()
        .expect("retired locator matches its replay-index digest");
    drop(compact);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_retired_correction_hides_older_retained_observation() {
    let root = temp_directory();
    let database = root.join("compact-v3-retired-correction.sqlite");
    let mut compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    let make_batch = |expected: Option<&str>, next: &str, revision: u32| {
        ObservationBatch::new_deterministic(
            "fixture.v3-correction",
            expected.map(str::to_owned),
            next,
            vec![StoredObservation {
                event_id: "corrected-event".to_owned(),
                revision,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-v3-correction".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 1,
                kind: ObservationKind::Activity {
                    category: format!("revision-{revision}"),
                },
            }],
        )
        .expect("construct deterministic correction batch")
    };

    compact
        .admit_batch(&make_batch(None, "cursor-v1", 0))
        .expect("admit retained original revision");
    compact
        .connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 2 WHERE singleton = 1",
            [],
        )
        .expect("set synthetic cutoff to retire the correction");
    compact
        .admit_batch(&make_batch(Some("cursor-v1"), "cursor-v2", 1))
        .expect("admit newer retired correction through D06");

    let visible_old_revision: i64 = compact
        .connection
        .query_row(
            "SELECT count(*)
               FROM agenturm_observations AS observation
              WHERE observation.event_id = 'corrected-event'
                AND observation.revision = 0
                AND NOT EXISTS (
                    SELECT 1 FROM agenturm_retired_observations AS retired
                     WHERE retired.source_id = 'fixture.v3-correction'
                       AND retired.event_id = observation.event_id
                       AND retired.revision > observation.revision
                )",
            [],
            |row| row.get(0),
        )
        .expect("query the correction predicate used by compact readers");
    assert_eq!(
        visible_old_revision, 0,
        "retired revision 1 suppresses retained revision 0"
    );
    let projected_revision: i64 = compact
        .connection
        .query_row(
            "SELECT revision FROM agenturm_retired_observations
              WHERE source_id = 'fixture.v3-correction'
                AND event_id = 'corrected-event'",
            [],
            |row| row.get(0),
        )
        .expect("read SQL-visible latest-retired projection");
    assert_eq!(projected_revision, 1);
    compact
        .check_integrity()
        .expect("D06 replay integrity remains valid");

    drop(compact);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_admission_uses_replay_manifest_atomically_for_retired_rows() {
    let root = temp_directory();
    let database = root.join("compact-v3-replay.sqlite");
    let mut compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    compact
        .connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 2 WHERE singleton = 1",
            [],
        )
        .expect("set synthetic cutoff to retire timestamp-one records");

    let make_batch = |expected: Option<&str>, next: &str, revision: u32, kind: ObservationKind| {
        ObservationBatch::new_deterministic(
            "fixture.v3-replay",
            expected.map(str::to_owned),
            next,
            vec![StoredObservation {
                event_id: "retired-event".to_owned(),
                revision,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-v3-replay".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 1,
                kind,
            }],
        )
        .expect("construct deterministic retired batch")
    };

    let retired = make_batch(
        None,
        "cursor-v1",
        2,
        ObservationKind::Activity {
            category: "synthetic".to_owned(),
        },
    );
    compact
        .admit_batch(&retired)
        .expect("admit retired revision through D06");
    let manifest_count: i64 = compact
        .connection
        .query_row(
            "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
          WHERE source_id = 'fixture.v3-replay'",
            [],
            |row| row.get(0),
        )
        .expect("read D06 manifest count");
    assert_eq!(manifest_count, 1);
    let legacy_retired_rows: i64 = compact
        .connection
        .query_row(
            "SELECT count(*) FROM agenturm_retired_observations
          WHERE source_id = 'fixture.v3-replay'",
            [],
            |row| row.get(0),
        )
        .expect("verify v3 does not use legacy retired table");
    assert_eq!(
        legacy_retired_rows, 1,
        "the SQL correction projection stores only the latest retired revision"
    );

    let replay = make_batch(
        Some("cursor-v1"),
        "cursor-v2",
        2,
        ObservationKind::Activity {
            category: "synthetic".to_owned(),
        },
    );
    compact
        .admit_batch(&replay)
        .expect("exact retired replay remains idempotent");
    let manifest_after_replay: i64 = compact
        .connection
        .query_row(
            "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
          WHERE source_id = 'fixture.v3-replay'",
            [],
            |row| row.get(0),
        )
        .expect("read manifest after replay");
    assert_eq!(
        manifest_after_replay, 1,
        "exact replay does not increment count"
    );

    let older = make_batch(
        Some("cursor-v2"),
        "cursor-v3",
        1,
        ObservationKind::Activity {
            category: "synthetic".to_owned(),
        },
    );
    assert!(matches!(
        compact.admit_batch(&older),
        Err(StoreError::EventConflict { .. })
    ));
    compact
        .check_integrity()
        .expect("retired revision manifest remains logically valid");
    compact
        .connection
        .execute(
            "DELETE FROM agenturm_retired_observations
              WHERE source_id = 'fixture.v3-replay'",
            [],
        )
        .expect("simulate missing SQL correction projection");
    assert!(
        compact.check_integrity().is_err(),
        "D06 integrity rejects a missing latest-revision projection"
    );
    compact
        .connection
        .execute(
            "DELETE FROM agenturm_v3_replay_blocks WHERE source_id = 'fixture.v3-replay'",
            [],
        )
        .expect("simulate unilateral whole-frame deletion");
    assert!(
        compact.check_integrity().is_err(),
        "integrated D06 validator rejects a deleted whole replay frame"
    );

    drop(compact);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_admission_batches_multiple_retired_events_into_replay_index() {
    let root = temp_directory();
    let database = root.join("compact-v3-replay-batch.sqlite");
    let mut compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    compact
        .connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 2 WHERE singleton = 1",
            [],
        )
        .expect("retire timestamp-one observations");
    let make_batch = |expected: Option<&str>, next: &str| {
        ObservationBatch::new_deterministic(
            "fixture.v3-replay-batch",
            expected.map(str::to_owned),
            next,
            ["retired-batch-a", "retired-batch-b"]
                .into_iter()
                .map(|event_id| StoredObservation {
                    event_id: event_id.to_owned(),
                    revision: 0,
                    identity: ObservationIdentity {
                        scope: StoredScope::Session,
                        session_id: Some("session-v3-replay-batch".to_owned()),
                        worker_id: None,
                        turn_id: None,
                        operation_id: None,
                    },
                    observed_at_unix_ns: 1,
                    kind: ObservationKind::Activity {
                        category: format!("content-{event_id}"),
                    },
                })
                .collect(),
        )
        .expect("construct two-event retired batch")
    };

    compact
        .admit_batch(&make_batch(None, "cursor-batch-1"))
        .expect("admit multiple retired events through the production batch path");
    let manifest_count: i64 = compact
        .connection
        .query_row(
            "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
             WHERE source_id = 'fixture.v3-replay-batch'",
            [],
            |row| row.get(0),
        )
        .expect("read batch manifest count");
    assert_eq!(manifest_count, 2);
    let transaction = compact
        .connection
        .unchecked_transaction()
        .expect("begin exact batch digest lookup");
    for event_id in ["retired-batch-a", "retired-batch-b"] {
        assert!(
            replay_index::prior_event_digest_in(
                &transaction,
                "fixture.v3-replay-batch",
                event_id,
                0,
            )
            .expect("read exact admitted event digest")
            .is_some(),
            "batch admission persists an exact digest for {event_id}"
        );
    }
    transaction
        .commit()
        .expect("close exact batch digest lookup");

    compact
        .admit_batch(&make_batch(Some("cursor-batch-1"), "cursor-batch-2"))
        .expect("admit exact batch replay");
    let manifest_after_replay: i64 = compact
        .connection
        .query_row(
            "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
             WHERE source_id = 'fixture.v3-replay-batch'",
            [],
            |row| row.get(0),
        )
        .expect("read manifest after exact batch replay");
    assert_eq!(
        manifest_after_replay, 2,
        "replay does not increment the manifest"
    );
    compact
        .check_integrity()
        .expect("batched admission preserves replay and projection integrity");

    drop(compact);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_retired_projection_replacement_is_atomic_and_revision_exact() {
    let root = temp_directory();
    let database = root.join("compact-v3-replay-projection-correction.sqlite");
    let mut compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    compact
        .connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 2 WHERE singleton = 1",
            [],
        )
        .expect("retire timestamp-one revisions");
    let make_batch = |expected: Option<&str>, next: &str, revision: u32| {
        ObservationBatch::new_deterministic(
            "fixture.v3-projection-correction",
            expected.map(str::to_owned),
            next,
            vec![StoredObservation {
                event_id: "same-event".to_owned(),
                revision,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-projection-correction".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 1,
                kind: ObservationKind::Activity {
                    category: format!("revision-{revision}"),
                },
            }],
        )
        .expect("construct exact retired revision")
    };
    compact
        .admit_batch(&make_batch(None, "cursor-v1", 1))
        .expect("admit initial retired revision");
    let original_projection_digest: Vec<u8> = compact
        .connection
        .query_row(
            "SELECT event_digest FROM agenturm_retired_observations
              WHERE source_id = 'fixture.v3-projection-correction'
                AND event_id = 'same-event'",
            [],
            |row| row.get(0),
        )
        .expect("read original projection digest");
    compact
        .connection
        .execute_batch(
            "CREATE TRIGGER fixture_abort_v3_projection_replacement
             BEFORE UPDATE ON agenturm_source_state
             WHEN NEW.source_id = 'fixture.v3-projection-correction'
             BEGIN
                 SELECT RAISE(ABORT, 'synthetic replacement failure');
             END;",
        )
        .expect("install synthetic failure after replay/projection writes");
    let correction = make_batch(Some("cursor-v1"), "cursor-v2", 2);
    assert!(compact.admit_batch(&correction).is_err());
    let projected_after_abort: i64 = compact
        .connection
        .query_row(
            "SELECT revision FROM agenturm_retired_observations
              WHERE source_id = 'fixture.v3-projection-correction'
                AND event_id = 'same-event'",
            [],
            |row| row.get(0),
        )
        .expect("read projection after aborted correction");
    let manifest_after_abort: i64 = compact
        .connection
        .query_row(
            "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
              WHERE source_id = 'fixture.v3-projection-correction'",
            [],
            |row| row.get(0),
        )
        .expect("read replay manifest after aborted correction");
    let digest_after_abort: Vec<u8> = compact
        .connection
        .query_row(
            "SELECT event_digest FROM agenturm_retired_observations
              WHERE source_id = 'fixture.v3-projection-correction'
                AND event_id = 'same-event'",
            [],
            |row| row.get(0),
        )
        .expect("read projection digest after aborted correction");
    assert_eq!(projected_after_abort, 1);
    assert_eq!(manifest_after_abort, 1);
    assert_eq!(
        digest_after_abort, original_projection_digest,
        "failed replacement restores the complete prior projection row"
    );
    compact
        .connection
        .execute_batch("DROP TRIGGER fixture_abort_v3_projection_replacement;")
        .expect("remove only synthetic failure trigger");
    compact
        .check_integrity()
        .expect("aborted replacement leaves replay and projection consistent");
    compact
        .admit_batch(&correction)
        .expect("admit exact correction after rollback");
    let revisions: i64 = compact
        .connection
        .query_row(
            "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
              WHERE source_id = 'fixture.v3-projection-correction'",
            [],
            |row| row.get(0),
        )
        .expect("read exact retained replay revisions");
    let projected_after_commit: i64 = compact
        .connection
        .query_row(
            "SELECT revision FROM agenturm_retired_observations
              WHERE source_id = 'fixture.v3-projection-correction'
                AND event_id = 'same-event'",
            [],
            |row| row.get(0),
        )
        .expect("read latest committed projection");
    assert_eq!(revisions, 2, "both exact revisions remain replayable");
    assert_eq!(
        projected_after_commit, 2,
        "only newest revision is projected"
    );
    compact
        .check_integrity()
        .expect("replacement projection agrees with exact replay revisions");
    drop(compact);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_integrity_rejects_projection_digest_revision_and_extra_rows() {
    let root = temp_directory();
    let database = root.join("compact-v3-replay-projection-integrity.sqlite");
    let mut compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    compact
        .connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 2 WHERE singleton = 1",
            [],
        )
        .expect("retire synthetic projection event");
    let batch = ObservationBatch::new_deterministic(
        "fixture.v3-projection-integrity",
        None,
        "cursor-v1",
        vec![StoredObservation {
            event_id: "integrity-event".to_owned(),
            revision: 3,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session-projection-integrity".to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 1,
            kind: ObservationKind::Activity {
                category: "synthetic".to_owned(),
            },
        }],
    )
    .expect("construct retired event");
    compact
        .admit_batch(&batch)
        .expect("admit retired event and projection");
    let correct_digest: Vec<u8> = compact
        .connection
        .query_row(
            "SELECT event_digest FROM agenturm_retired_observations
              WHERE source_id = 'fixture.v3-projection-integrity'
                AND event_id = 'integrity-event'",
            [],
            |row| row.get(0),
        )
        .expect("read original projection digest");
    compact
        .check_integrity()
        .expect("untampered replay and projection fixture starts valid");
    compact
        .connection
        .execute(
            "UPDATE agenturm_retired_observations SET event_digest = zeroblob(32)
              WHERE source_id = 'fixture.v3-projection-integrity'",
            [],
        )
        .expect("tamper projection digest");
    assert!(
        compact.check_integrity().is_err(),
        "digest mismatch is rejected"
    );
    compact
        .connection
        .execute(
            "UPDATE agenturm_retired_observations SET event_digest = ?1
              WHERE source_id = 'fixture.v3-projection-integrity'",
            [correct_digest],
        )
        .expect("restore original projection digest");
    compact
        .check_integrity()
        .expect("restored original digest returns fixture to valid state");
    compact
        .connection
        .execute(
            "UPDATE agenturm_retired_observations SET revision = 2
              WHERE source_id = 'fixture.v3-projection-integrity'",
            [],
        )
        .expect("tamper projected latest revision");
    assert!(
        compact.check_integrity().is_err(),
        "stale revision is rejected"
    );
    compact
        .connection
        .execute(
            "UPDATE agenturm_retired_observations SET revision = 3
              WHERE source_id = 'fixture.v3-projection-integrity'",
            [],
        )
        .expect("restore exact latest revision");
    compact
        .check_integrity()
        .expect("restored latest revision returns fixture to valid state");
    compact
        .connection
        .execute(
            "INSERT INTO agenturm_retired_observations
                (source_id, event_id, revision, event_digest)
             VALUES ('fixture.v3-projection-integrity', 'ghost-event', 0, zeroblob(32))",
            [],
        )
        .expect("install extra SQL projection row absent from replay index");
    assert!(
        compact.check_integrity().is_err(),
        "extra projection row is rejected"
    );
    drop(compact);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_v3_retired_replay_projection_rolls_back_with_failed_admission() {
    let root = temp_directory();
    let database = root.join("compact-v3-replay-rollback.sqlite");
    let mut compact = CompactStore::create_fresh_v3(&database).expect("create fresh compact v3");
    compact
        .connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 2 WHERE singleton = 1",
            [],
        )
        .expect("retire timestamp-one observations");
    compact
        .connection
        .execute(
            "INSERT INTO agenturm_source_state(source_id, cursor)
             VALUES ('fixture.v3-rollback', 'cursor-before')",
            [],
        )
        .expect("seed exact synthetic source cursor");
    compact
        .connection
        .execute_batch(
            "CREATE TRIGGER fixture_abort_v3_cursor_update
             BEFORE UPDATE ON agenturm_source_state
             BEGIN
                 SELECT RAISE(ABORT, 'synthetic late admission failure');
             END;",
        )
        .expect("install a late synthetic abort trigger");
    let batch = ObservationBatch::new_deterministic(
        "fixture.v3-rollback",
        Some("cursor-before".to_owned()),
        "cursor-after",
        ["retired-event-a", "retired-event-b"]
            .into_iter()
            .map(|event_id| StoredObservation {
                event_id: event_id.to_owned(),
                revision: 1,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-rollback".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 1,
                kind: ObservationKind::Activity {
                    category: format!("synthetic-{event_id}"),
                },
            })
            .collect(),
    )
    .expect("construct synthetic retired event");
    assert!(compact.admit_batch(&batch).is_err());
    for table in [
        "agenturm_v3_replay_manifest",
        "agenturm_v3_replay_blocks",
        "agenturm_v3_replay_overflow",
        "agenturm_retired_observations",
        "agenturm_ingest_receipts",
        "agenturm_history_batches",
    ] {
        let count: i64 = compact
            .connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count rolled-back rows");
        assert_eq!(count, 0, "{table} rolls back with failed admission");
    }
    let cursor: String = compact
        .connection
        .query_row(
            "SELECT cursor FROM agenturm_source_state
              WHERE source_id = 'fixture.v3-rollback'",
            [],
            |row| row.get(0),
        )
        .expect("read unchanged source cursor");
    assert_eq!(cursor, "cursor-before");
    drop(compact);
    fs::remove_dir_all(root).expect("remove only test-owned temporary directory");
}
