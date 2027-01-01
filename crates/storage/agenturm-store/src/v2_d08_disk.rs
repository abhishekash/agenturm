//! Explicit D08 archive qualification runner.
//!
//! This ignored test uses only synthetic, disposable data. It exercises the
//! real D04 `compact_one_batch` path and D05 tiered reader, but is deliberately
//! not connected to ordinary admission or history reads. The existing grant
//! contract currently maps only `tool` among the seven A06 fixture families;
//! unsupported families are recorded as BLOCKED rather than replaced by
//! smaller smoke profiles.

use crate::CompactStore;
use crate::history_compactor::{self, ArchiveGrantTarget, HistoryCompactionGrant};
use crate::tiered_history::{
    self, Coverage, ReadBudgets, ReadWork, ResolvedCompactSnapshot, TieredHistoryQuery,
};
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CommitOutcome, CompactContentGrant, ContentGrantScope, ContentKind, MetadataGrant,
    MetadataGrantKind, MetadataGrantScope, ObservationBatch, ObservationIdentity, ObservationKind,
    Store, StoredObservation, StoredScope,
};
use agenturm_kernel::{ExtensionId, Observation};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const EVIDENCE_SCHEMA: &str = "agenturm-storage-v2-archive-evidence/3";
const FORMAT_V5: i64 = 5;
const COMPACT_FORMAT_MARKER: &str = "agenturm.storage-v2.schema-36.compact";
const ATTESTATION_SCHEMA: &str = "agenturm-storage-v2-d08-runner-attestation/2";
const SEED: u32 = 35_035;
const SOURCES: [&str; 2] = ["fixture.storage-a", "fixture.storage-b"];
const BASE_TIME_NS: u64 = 1_700_000_000_000_000_000;
const TOOL_HEAVY_A01_SHA256: &str =
    "dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37";
const TOOL_RECORDS_PER_SOURCE: usize = 10_000;
const TOOL_SESSIONS_PER_SOURCE: usize = 100;
const ADMISSION_BATCH_RECORDS: usize = 256;
const DEFAULT_CANDIDATE_KEYS: usize = 4_096;
const PAGE_SIZE: u32 = 4_096;
const APPROVAL_REF: &str = "owner-approval-2026-12-22";
const SPARSE_LOCATOR_LIMIT: usize = 536;
const CONTINUOUS_LOCATOR_LIMIT: usize = 136;
const VM_STEP_LIMIT: u64 = 65_536;
const SPARSE_PAGER_ACQUISITION_LIMIT: u64 = 4_096;
const CONTINUOUS_PAGER_ACQUISITION_LIMIT: u64 = 2_048;
const CONTENT_KINDS: [ContentKind; 17] = [
    ContentKind::PiUserText,
    ContentKind::PiEditDetail,
    ContentKind::PiMcpDetail,
    ContentKind::ClaudeMcpPayload,
    ContentKind::CodexUserText,
    ContentKind::ClaudeUserText,
    ContentKind::KiroUserText,
    ContentKind::OpenCodeUserText,
    ContentKind::OpenCodeAssistantText,
    ContentKind::CodexMcpPayload,
    ContentKind::CodexEditDetail,
    ContentKind::ClaudeEditDetail,
    ContentKind::OpenCodeEditDetail,
    ContentKind::CodexCommandDetail,
    ContentKind::TelemetrySpanPayload,
    ContentKind::EvalResultDetail,
    ContentKind::TelemetryLogText,
];

#[derive(Clone, Copy)]
struct A06Profile {
    name: &'static str,
    producer_records: usize,
    observations: usize,
    sessions: usize,
    kinds: &'static [&'static str],
    archive_blocker: &'static str,
}

const A06_PROFILES: [A06Profile; 7] = [
    A06Profile {
        name: "tiny",
        producer_records: 1_000,
        observations: 1_000,
        sessions: 10,
        kinds: &["usage"],
        archive_blocker: "V5 metadata grants and the test-only compactor bridge support usage; the runner does not implement the exact full A01 tiny-usage fixture admission/parity path",
    },
    A06Profile {
        name: "standard",
        producer_records: 20_000,
        observations: 20_000,
        sessions: 200,
        kinds: &["usage"],
        archive_blocker: "V5 metadata grants and the test-only compactor bridge support usage; the runner does not implement the exact full A01 standard-usage fixture admission/parity path",
    },
    A06Profile {
        name: "large",
        producer_records: 1_000_000,
        observations: 1_000_000,
        sessions: 2_000,
        kinds: &["usage"],
        archive_blocker: "V5 metadata grants and the test-only compactor bridge support usage; the one-million-row A01 generator/admission/parity path is not implemented in this runner",
    },
    A06Profile {
        name: "tool-heavy",
        producer_records: 20_000,
        observations: 20_000,
        sessions: 200,
        kinds: &["tool"],
        archive_blocker: "",
    },
    A06Profile {
        name: "telemetry-heavy",
        producer_records: 100_000,
        observations: 150_000,
        sessions: 200,
        kinds: &["metric_point", "trace_span", "trace_span_summary"],
        archive_blocker: "The runner does not implement the exact full A01 telemetry fixture generator/parity path; trace-span metadata compaction excludes attached telemetry text, which must remain present and counted",
    },
    A06Profile {
        name: "payload-heavy",
        producer_records: 4_000,
        observations: 8_000,
        sessions: 200,
        kinds: &["trace_span", "trace_span_summary"],
        archive_blocker: "The runner does not implement the exact full A01 payload-heavy fixture path, and D04 metadata compaction does not archive attached telemetry payload-table text; payload rows may not be pruned or omitted from footprint accounting",
    },
    A06Profile {
        name: "long-id",
        producer_records: 20_000,
        observations: 20_000,
        sessions: 200,
        kinds: &["usage"],
        archive_blocker: "V5 metadata grants and the test-only compactor bridge support usage; the runner does not implement the exact full A01 long-ID fixture admission/parity path",
    },
];

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct LogicalRecord {
    pub(crate) source_id: String,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) observed_at_unix_ns: u64,
    pub(crate) scope: &'static str,
    pub(crate) session_id: Option<String>,
    pub(crate) worker_id: Option<String>,
    pub(crate) turn_id: Option<String>,
    pub(crate) operation_id: Option<String>,
    pub(crate) kind: Value,
}

#[derive(Clone, Debug, Serialize)]
struct ReadEvidence {
    workload: &'static str,
    source_id: String,
    session_id: String,
    result_count: usize,
    has_more: bool,
    coverage: &'static str,
    work: ReadWorkEvidence,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct ReadWorkEvidence {
    candidate_keys: usize,
    locator_visits: usize,
    latest_revision_probes: usize,
    revalidation_probes: usize,
    locator_work_units: usize,
    sqlite_vm_steps: u64,
    completed_sql_statements: u64,
    progress_callbacks: u64,
    pager_page_acquisitions: u64,
    pager_cache_misses: u64,
    pager_page_acquisition_overshoot: u64,
    decoded_records: usize,
    decoded_bytes: usize,
    block_reads: usize,
}

impl From<ReadWork> for ReadWorkEvidence {
    fn from(work: ReadWork) -> Self {
        Self {
            candidate_keys: work.candidate_keys,
            locator_visits: work.locator_visits,
            latest_revision_probes: work.latest_revision_probes,
            revalidation_probes: work.revalidation_probes,
            locator_work_units: work.locator_work_units,
            sqlite_vm_steps: work.sqlite_vm_steps,
            completed_sql_statements: work.completed_sql_statements,
            progress_callbacks: work.progress_callbacks,
            pager_page_acquisitions: work.pager_page_acquisitions,
            pager_cache_misses: work.pager_cache_misses,
            pager_page_acquisition_overshoot: work.pager_page_acquisition_overshoot,
            decoded_records: work.decoded_records,
            decoded_bytes: work.decoded_bytes,
            block_reads: work.block_reads,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct FileEvidence {
    path: String,
    role: &'static str,
    bytes: u64,
    allocated_bytes: Option<u64>,
    sha256: String,
}

#[derive(Clone, Debug, Serialize)]
struct LayoutEvidence {
    raw_bytes: u64,
    allocated_bytes: Option<u64>,
    files: Vec<FileEvidence>,
    role_bytes: BTreeMap<&'static str, RoleBytes>,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
struct RoleBytes {
    bytes: u64,
    allocated_bytes: u64,
}

#[derive(Clone, Debug)]
struct ComponentAttribution {
    bytes: Option<u64>,
    database_sha256: String,
}

#[derive(Clone, Debug)]
struct DatabaseEvidence {
    page_size: u64,
    page_count: u64,
    free_pages: u64,
    components: BTreeMap<&'static str, ComponentAttribution>,
}

struct DatabaseInspection {
    page_size: u64,
    page_count: u64,
    free_pages: u64,
    component_bytes: Option<BTreeMap<String, u64>>,
}

#[test]
#[ignore = "full D08 disk qualification writes the full synthetic A06 tool-heavy profile; set AGENTURM_D08_OUTPUT_DIR to a new directory outside HOME"]
fn d08_archive_qualification_runner() {
    let output_root = reserve_output_root();
    let candidate_sha = current_candidate_sha();
    let report = catch_qualification_panic(candidate_sha.clone(), || {
        qualify_supported_profile(&output_root, candidate_sha)
    });
    persist_qualification_report(&output_root, &report);
    println!(
        "D08 runner status={} evidence={} attestation={} checksums={}",
        report.status,
        output_root.join("d08-evidence.json").display(),
        output_root.join("archive-attestation.json").display(),
        output_root.join("checksums.json").display(),
    );
    match report.status {
        "PASS" => {}
        "FAIL" => panic!(
            "D08 runner qualification status=FAIL; evidence={} attestation={} checksums={}",
            output_root.join("d08-evidence.json").display(),
            output_root.join("archive-attestation.json").display(),
            output_root.join("checksums.json").display(),
        ),
        "BLOCKED" => panic!(
            "D08 runner qualification status=BLOCKED; evidence={} attestation={} checksums={}",
            output_root.join("d08-evidence.json").display(),
            output_root.join("archive-attestation.json").display(),
            output_root.join("checksums.json").display(),
        ),
        status => panic!("D08 runner produced unknown qualification status={status}"),
    }
}

#[test]
fn d08_profile_api_blockers_are_explicit_and_never_use_smoke_counts() {
    let tool_mapping = ContentKind::PiMcpDetail
        .observation_kind_name()
        .expect("tool content grant maps to an observation kind");
    assert_eq!(tool_mapping, "tool");
    for profile in A06_PROFILES {
        let all_kinds_have_exact_grant = profile.kinds.iter().all(|kind| {
            CONTENT_KINDS
                .iter()
                .any(|grant_kind| grant_kind.observation_kind_name() == Some(*kind))
        });
        if all_kinds_have_exact_grant {
            assert_eq!(profile.name, "tool-heavy");
            assert!(profile.archive_blocker.is_empty());
        } else {
            assert_ne!(profile.name, "tool-heavy");
            assert!(
                !profile.archive_blocker.is_empty(),
                "{} must state its archive API blocker",
                profile.name
            );
            assert!(
                profile.producer_records >= 1_000 || profile.name == "large",
                "{} must use the full A06 profile, not a smoke count",
                profile.name
            );
        }
    }
    assert_eq!(
        A06_PROFILES
            .iter()
            .find(|profile| profile.name == "large")
            .unwrap()
            .producer_records,
        1_000_000
    );
}

#[test]
fn d08_full_tool_heavy_projection_matches_a01_contract() {
    let expected_rows = SOURCES
        .into_iter()
        .flat_map(|source_id| {
            (0..TOOL_RECORDS_PER_SOURCE)
                .map(move |number| logical_record_from_stored(source_id, &tool_observation(number)))
        })
        .collect::<Vec<_>>();
    assert_eq!(a01_projection_digest(&expected_rows), TOOL_HEAVY_A01_SHA256);

    let mut changed_admitted_row = expected_rows;
    changed_admitted_row[0].observed_at_unix_ns += 1;
    assert_ne!(
        a01_projection_digest(&changed_admitted_row),
        TOOL_HEAVY_A01_SHA256,
        "changing an admitted row must invalidate the frozen A01 digest"
    );
}

#[test]
fn d08_inspection_preserves_and_inventories_preexisting_shm() {
    let root = temporary_d08_dir("shm");
    let fixture = root.join("fixture");
    let inspection = root.join("inspection");
    fs::create_dir(&fixture).expect("create synthetic fixture directory");
    create_private_dir(&inspection);
    let database = fixture.join("history.sqlite");
    let connection = Connection::open(&database).expect("create synthetic SQLite database");
    connection
        .execute_batch("CREATE TABLE sample (value TEXT); INSERT INTO sample VALUES ('fixture');")
        .expect("populate synthetic SQLite database");
    drop(connection);

    let shm = PathBuf::from(format!("{}-shm", database.display()));
    let shm_bytes = vec![0x5a; 173];
    fs::write(&shm, &shm_bytes).expect("create deterministic pre-existing SHM sidecar");

    let inspected = inspect_database_copy(&database, &inspection.join("history.sqlite"));
    assert!(inspected.page_count > 0);
    assert_eq!(
        fs::read(&shm).expect("read source SHM after inspection"),
        shm_bytes
    );
    let inventory = inventory_layout(&fixture);
    let shm_entry = inventory
        .files
        .iter()
        .find(|file| file.path == "history.sqlite-shm")
        .expect("fixture inventory includes the pre-existing SHM sidecar");
    assert_eq!(shm_entry.role, "shm");
    assert_eq!(shm_entry.bytes, 173);
    assert_eq!(
        inventory.raw_bytes,
        database.metadata().unwrap().len() + 173
    );

    fs::remove_dir_all(&root).expect("remove disposable SHM fixture");
}

#[test]
fn d08_qualification_panic_persists_candidate_bound_failure_and_checksums() {
    let output_root = temporary_d08_dir("panic");
    let candidate_sha = "d".repeat(40);
    let report = catch_qualification_panic(Some(candidate_sha.clone()), || {
        assert_corrupt_probe(false);
        unreachable!("a failed corruption probe must panic")
    });

    assert_eq!(report.status, "FAIL");
    assert_eq!(report.evidence["qualification_status"], "FAIL");
    assert_eq!(report.evidence["candidate_sha"], candidate_sha);
    assert_eq!(
        report.evidence["qualification_error"]["candidate_sha"],
        candidate_sha
    );
    assert!(
        report.evidence["qualification_error"]["message"]
            .as_str()
            .unwrap()
            .contains("D07 corrupt-block behavior must fail closed")
    );
    assert_eq!(report.attestation["status"], "FAIL");
    assert_eq!(report.attestation["candidate_sha"], candidate_sha);
    assert_eq!(
        report.attestation["qualification_scope"]["v5_composed_qualification"]["status"],
        "EXERCISED"
    );
    assert_eq!(
        report.attestation["qualification_scope"]["d08i_page_pager"]["status"],
        "MEASURED_WITHIN_APPROVED_CEILINGS"
    );
    assert_eq!(
        report.attestation["qualification_scope"]["strict_pager_runtime_bound"]["status"],
        "BLOCKED"
    );

    persist_qualification_report(&output_root, &report);
    let evidence_path = output_root.join("d08-evidence.json");
    let attestation_path = output_root.join("archive-attestation.json");
    let checksums: Value = serde_json::from_slice(
        &fs::read(output_root.join("checksums.json")).expect("read checksums manifest"),
    )
    .expect("parse checksums manifest");
    for (name, path) in [
        ("d08-evidence.json", &evidence_path),
        ("archive-attestation.json", &attestation_path),
    ] {
        let checksum = checksums["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["path"] == name)
            .expect("checksums manifest contains persisted failure artifact");
        assert_eq!(checksum["sha256"], sha256_file(path));
        assert_eq!(
            checksum["bytes"],
            fs::metadata(path)
                .expect("inspect persisted failure artifact")
                .len()
        );
    }

    fs::remove_dir_all(&output_root).expect("remove disposable panic evidence");
}

struct QualificationReport {
    status: &'static str,
    evidence: Value,
    attestation: Value,
}

fn catch_qualification_panic(
    candidate_sha: Option<String>,
    qualification: impl FnOnce() -> QualificationReport,
) -> QualificationReport {
    match catch_unwind(AssertUnwindSafe(qualification)) {
        Ok(report) => report,
        Err(payload) => {
            qualification_failure_report(candidate_sha, panic_payload_message(payload.as_ref()))
        }
    }
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|message| (*message).to_owned())
        })
        .unwrap_or_else(|| "qualification panicked with a non-string payload".to_owned());
    message.chars().take(2_048).collect()
}

fn qualification_failure_report(
    candidate_sha: Option<String>,
    message: String,
) -> QualificationReport {
    let error = json!({
        "stage": "supported-profile qualification",
        "candidate_sha": candidate_sha,
        "message": message,
    });
    QualificationReport {
        status: "FAIL",
        evidence: json!({
            "schema": EVIDENCE_SCHEMA,
            "qualification_status": "FAIL",
            "candidate_sha": candidate_sha,
            "qualification_error": error,
            "qualification_scope": qualification_scope(),
            "fixtures": {},
            "safety": {
                "candidate_sha": candidate_sha,
                "checks": {},
                "blocked_reason": "supported-profile qualification terminated before safety results were assembled",
            },
            "decode": {
                "candidate_sha": candidate_sha,
                "test": "v2_d08_decode_bounds",
                "workloads": {},
                "blocked_reason": "supported-profile qualification terminated before decode results were assembled",
            },
        }),
        attestation: json!({
            "schema": ATTESTATION_SCHEMA,
            "candidate_sha": candidate_sha,
            "status": "FAIL",
            "qualification_error": error,
            "qualification_scope": qualification_scope(),
            "checksums_path": "checksums.json",
            "evidence_path": "d08-evidence.json",
        }),
    }
}

fn qualification_scope() -> Value {
    json!({
        "archive_format": "V5-composed",
        "v5_composed_qualification": {
            "status": "EXERCISED",
            "reason": "The runner creates fresh format V5 with both typed metadata grants and the ordered locator index; V4 DDL/reader compatibility remains covered by the exact V4 contract tests.",
        },
        "d08i_page_pager": {
            "status": "MEASURED_WITHIN_APPROVED_CEILINGS",
            "reason": "Sparse and continuous V5 reads report locator work, completed-statement VM steps, pager cache hit+miss acquisitions, misses, callbacks, and coverage against owner-approved measured ceilings. These are not a strict runtime pager bound.",
        },
        "strict_pager_runtime_bound": {
            "status": "BLOCKED",
            "reason": "SQLite pager cache counters are sampled by progress callbacks and completed-statement reporting; maximum runtime overshoot cannot be proven.",
        },
    })
}

fn persist_qualification_report(output_root: &Path, report: &QualificationReport) {
    for name in [
        "d08-evidence.json",
        "archive-attestation.json",
        "checksums.json",
    ] {
        let path = output_root.join(name);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => panic!(
                "refusing to overwrite prior D08 qualification artifact {}",
                path.display()
            ),
            Err(error) => panic!(
                "inspect D08 artifact destination {}: {error}",
                path.display()
            ),
        }
    }
    write_json(&output_root.join("d08-evidence.json"), &report.evidence);
    write_json(
        &output_root.join("archive-attestation.json"),
        &report.attestation,
    );
    write_json(
        &output_root.join("checksums.json"),
        &checksum_manifest(output_root),
    );
}

fn qualify_supported_profile(
    output_root: &Path,
    candidate_sha: Option<String>,
) -> QualificationReport {
    let work_root = output_root.join(".working");
    create_private_dir(&work_root);
    create_private_dir(&output_root.join("fixtures"));
    let fixture_root = output_root.join("fixtures/tool-heavy");
    create_private_dir(&fixture_root);

    let baseline_work = work_root.join("baseline");
    let archive_work = work_root.join("archive");
    create_private_dir(&baseline_work);
    create_private_dir(&archive_work);
    let baseline_path = baseline_work.join("history.sqlite");
    let archive_path = archive_work.join("history.sqlite");

    let mut baseline = Store::open_fresh_with_page_size(&baseline_path, PAGE_SIZE)
        .expect("create fresh synthetic V1 A06 tool-heavy store");
    let mut archive = CompactStore::create_fresh_v5(&archive_path)
        .expect("create genuine fresh composed compact-v5 A06 tool-heavy store");
    let archive_page_size: i64 = archive
        .diagnostic_connection()
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .expect("read compact-v5 page size");
    assert_eq!(
        archive_page_size,
        i64::from(PAGE_SIZE),
        "matched V1/V5 fixture page sizes are required"
    );
    baseline
        .connection
        .pragma_update(None, "wal_autocheckpoint", 0)
        .expect("disable V1 autocheckpoint for equivalent sealing");
    archive
        .diagnostic_connection()
        .pragma_update(None, "wal_autocheckpoint", 0)
        .expect("disable V5 autocheckpoint for equivalent sealing");

    let (mut expected_rows, last_batch) = admit_full_tool_heavy(&mut baseline, &mut archive);
    sort_logical_records(&mut expected_rows);
    let expected_digest = logical_digest(&expected_rows);
    assert_eq!(
        a01_projection_digest(&expected_rows),
        TOOL_HEAVY_A01_SHA256,
        "admitted full-profile rows must match the official A01 tool-heavy digest"
    );

    let archive_format_version = archive_format_version(&archive);
    let format_marker: String = archive
        .diagnostic_connection()
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key='storage_format'",
            [],
            |row| row.get(0),
        )
        .expect("read compact-v5 format marker");
    let format_version: String = archive
        .diagnostic_connection()
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key='storage_format_version'",
            [],
            |row| row.get(0),
        )
        .expect("read compact-v5 format version");
    assert_eq!(archive_format_version, FORMAT_V5);
    assert_eq!(format_marker, COMPACT_FORMAT_MARKER);
    assert_eq!(format_version.parse::<i64>().ok(), Some(FORMAT_V5));
    archive
        .diagnostic_connection()
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('read_incarnation', '0123456789abcdef0123456789abcdef')",
            [],
        )
        .expect("install a deterministic synthetic read incarnation for D04/D05");
    let retention_cutoff: i64 = archive
        .diagnostic_connection()
        .query_row(
            "SELECT cutoff_unix_ns FROM agenturm_retention_state WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .expect("read retention cutoff before measuring unpruned data");
    assert_eq!(retention_cutoff, 0, "archive fixture must remain unpruned");

    let mut archive_writer = open_bridge_connection(&archive_path);
    let tool_grants = install_tool_grants(&mut archive);
    let mut compaction_calls = 0usize;
    let mut archived_records = 0usize;
    for source_id in SOURCES {
        for session_index in 0..TOOL_SESSIONS_PER_SOURCE {
            let session_id = session_name(session_index);
            let grant = test_grant(
                archive.diagnostic_connection(),
                source_id,
                &session_id,
                tool_grants
                    .get(source_id)
                    .expect("typed content grant is persisted for each source"),
            );
            loop {
                compaction_calls += 1;
                let outcome = history_compactor::compact_one_batch(
                    &mut archive_writer,
                    &grant,
                    i64::MAX as u64,
                    None,
                    &[],
                )
                .expect("compact one bounded batch through the D04 primitive");
                assert_eq!(
                    outcome.oversized_records, 0,
                    "the full A06 tool-heavy profile must not silently omit records"
                );
                assert_eq!(
                    outcome.selected_records, outcome.archived_records,
                    "every selected fixture record must receive an exact archive locator"
                );
                archived_records += outcome.archived_records;
                if outcome.archived_records == 0 {
                    assert!(!outcome.committed);
                    assert_eq!(outcome.selected_records, 0);
                    break;
                }
                assert!(outcome.committed);
            }
        }
    }
    assert_eq!(archived_records, expected_rows.len());
    let revoked_content_scope = tool_grants
        .get(SOURCES[0])
        .expect("tool source grant exists")
        .scope()
        .clone();
    let revoked_content_authority = test_grant(
        archive.diagnostic_connection(),
        SOURCES[0],
        &session_name(0),
        tool_grants
            .get(SOURCES[0])
            .expect("tool source grant exists"),
    );
    let metadata_grant_authority =
        metadata_grant_authority_probe(&work_root.join("metadata-grant-authority.sqlite"));
    let owner_cap_probe = owner_cap_and_nullable_cursor_probe(&archive, &tool_grants);

    let replay_outcome = archive
        .admit_batch(&last_batch)
        .expect("replay an exact admitted batch after its records are archived");
    let exact_replay_after_compaction = replay_outcome.replayed();
    assert!(
        exact_replay_after_compaction,
        "D06 replay protection must survive compaction"
    );
    archive
        .check_integrity()
        .expect("validate replay index, exact composed V5 locators, and archived envelopes");

    let (mut archive_rows, read_evidence, privacy_probe) =
        read_and_compare_tiered(&archive, &archive_path, &expected_rows, &tool_grants);
    sort_logical_records(&mut archive_rows);
    let archive_digest = logical_digest(&archive_rows);
    assert_eq!(archive_digest, expected_digest);
    assert_exact_logical_parity("archive V5", &archive_rows, &expected_rows);
    assert!(
        archive
            .revoke_evidence_content(&revoked_content_scope)
            .expect("revoke exact persisted content grant")
    );
    let content_grant_revocation_denied = matches!(
        history_compactor::compact_one_batch(
            &mut archive_writer,
            &revoked_content_authority,
            i64::MAX as u64,
            None,
            &[],
        ),
        Err(history_compactor::HistoryCompactionError::GrantChanged)
    );
    assert!(
        content_grant_revocation_denied,
        "revoked persisted content grant must deny another archive batch"
    );
    let baseline_rows = baseline
        .observations()
        .expect("read all V1 observations for logical parity");
    let mut baseline_rows = baseline_rows
        .iter()
        .map(|(source_id, observation)| logical_record_from_stored(source_id, observation))
        .collect::<Vec<_>>();
    sort_logical_records(&mut baseline_rows);
    let baseline_digest = logical_digest(&baseline_rows);
    assert_eq!(baseline_digest, expected_digest);
    assert_exact_logical_parity("baseline V1", &baseline_rows, &expected_rows);

    let locator_rows: i64 = archive
        .diagnostic_connection()
        .query_row(
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators",
            [],
            |row| row.get(0),
        )
        .expect("count v4 locators");
    let archived_locators: i64 = archive
        .diagnostic_connection()
        .query_row(
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators WHERE state='archive'",
            [],
            |row| row.get(0),
        )
        .expect("count archived locators");
    let hot_rows: i64 = archive
        .diagnostic_connection()
        .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
            row.get(0)
        })
        .expect("count hot rows after compaction");
    assert_eq!(locator_rows, expected_rows.len() as i64);
    assert_eq!(archived_locators, expected_rows.len() as i64);
    assert_eq!(hot_rows, 0);
    let replay_rows = replay_inventory(archive.diagnostic_connection());
    assert_eq!(
        replay_rows["agenturm_ingest_receipts"].as_i64(),
        Some(80),
        "all full-profile admission receipts remain in replay protection"
    );
    assert_eq!(
        replay_rows["agenturm_history_batches"].as_i64(),
        Some(80),
        "all full-profile history batches remain accounted"
    );
    drop(archive_writer);
    let baseline_quiescence = checkpoint_and_close(&baseline.connection);
    let archive_quiescence = checkpoint_and_close(archive.diagnostic_connection());
    drop(archive);
    drop(baseline);
    assert!(baseline_quiescence && archive_quiescence);

    let baseline_snapshot = fixture_root.join("baseline");
    let archive_snapshot = fixture_root.join("archive");
    create_private_dir(&baseline_snapshot);
    create_private_dir(&archive_snapshot);
    copy_sqlite_family(&baseline_path, &baseline_snapshot.join("history.sqlite"));
    copy_sqlite_family(&archive_path, &archive_snapshot.join("history.sqlite"));
    assert_quiescent_sqlite_copy(&baseline_snapshot.join("history.sqlite"));
    assert_quiescent_sqlite_copy(&archive_snapshot.join("history.sqlite"));

    let inspection_dir = work_root.join("inspection");
    create_private_dir(&inspection_dir);
    let database_inspection = inspect_database_copy(
        &archive_snapshot.join("history.sqlite"),
        &inspection_dir.join("history.sqlite"),
    );
    let baseline_file = inventory_layout(&baseline_snapshot);
    let archive_file = inventory_layout(&archive_snapshot);
    let main_digest = archive_file
        .files
        .iter()
        .find(|file| file.role == "main")
        .expect("archive inventory contains its main database")
        .sha256
        .clone();
    let database_evidence = attribute_database(&database_inspection, &main_digest);
    let ratio = match (baseline_file.allocated_bytes, archive_file.allocated_bytes) {
        (Some(baseline_bytes), Some(archive_bytes)) if baseline_bytes > 0 => {
            Some(archive_bytes as f64 / baseline_bytes as f64)
        }
        _ => None,
    };
    let ratio_passed = match (baseline_file.allocated_bytes, archive_file.allocated_bytes) {
        (Some(baseline_bytes), Some(archive_bytes)) if baseline_bytes > 0 => {
            archive_bytes.saturating_mul(100) <= baseline_bytes.saturating_mul(30)
        }
        _ => false,
    };
    let fixture_status = if ratio.is_none() {
        "BLOCKED"
    } else if ratio_passed {
        "MEASURED_WITHIN_LIMIT"
    } else {
        "FAIL"
    };

    let corrupt_probe = corrupt_block_is_rejected(
        &archive_snapshot.join("history.sqlite"),
        &work_root.join("corrupt-probe.sqlite"),
    );
    assert_corrupt_probe(corrupt_probe);
    let runner_probe_status = if candidate_sha.is_some() {
        "passed"
    } else {
        "passed_unbound_candidate"
    };

    let layout_evidence = |layout: &str, inventory: &LayoutEvidence| {
        json!({
            "layout": layout,
            "database": "history.sqlite",
            "quiescence": {
                "store_stopped": true,
                "connections_closed": true,
                "checkpointed": true,
            },
            "inventory": inventory,
        })
    };
    let archive_accounting = overhead_accounting_json(
        archive_file.allocated_bytes,
        &archive_file,
        &database_evidence,
        &main_digest,
    );

    let mut evidence_fixtures = serde_json::Map::new();
    for profile in A06_PROFILES {
        if profile.name == "tool-heavy" {
            evidence_fixtures.insert(
                profile.name.to_owned(),
                json!({
                    "baseline": layout_evidence(
                        "fixtures/tool-heavy/baseline",
                        &baseline_file,
                    ),
                    "archive": {
                        "layout": "fixtures/tool-heavy/archive",
                        "database": "history.sqlite",
                        "quiescence": {
                            "store_stopped": true,
                            "connections_closed": true,
                            "checkpointed": true,
                        },
                        "accounting": archive_accounting,
                    },
                }),
            );
        } else {
            evidence_fixtures.insert(
                profile.name.to_owned(),
                json!({"blocked": profile.archive_blocker}),
            );
        }
    }

    let safety_blocker = "candidate-bound outcomes for the existing v2_d07_access, v2_d07_mixed, and v2_d07_corrupt Rust tests are not available in this worktree; runner probes below are separately attested and are not substituted for those named outcomes";
    let decode_blocker = "ReadWork reports decoded records/bytes and block reads as diagnostics; no owner-approved decode-memory ceiling or process peak-memory instrumentation exists";
    let read_bounds =
        read_bounds_evidence(&read_evidence, candidate_sha.as_deref(), &owner_cap_probe);
    let pager_runtime_bound = json!({
        "candidate_sha": candidate_sha,
        "test": "v2_d08_pager_hard_bound",
        "status": "BLOCKED",
        "reason": "SQLite pager cache hit+miss counters are sampled after statements and by progress callbacks; the maximum runtime overshoot cannot be proven.",
        "measured_acquisition_ceilings": {
            "sparse": SPARSE_PAGER_ACQUISITION_LIMIT,
            "continuous": CONTINUOUS_PAGER_ACQUISITION_LIMIT,
        },
        "measured_samples_within_ceilings": read_bounds["workloads"]["sparse"]["pager_page_acquisitions"]
            .as_u64()
            .is_some_and(|value| value <= SPARSE_PAGER_ACQUISITION_LIMIT)
            && read_bounds["workloads"]["continuous"]["pager_page_acquisitions"]
                .as_u64()
                .is_some_and(|value| value <= CONTINUOUS_PAGER_ACQUISITION_LIMIT),
    });
    let evidence = json!({
        "schema": EVIDENCE_SCHEMA,
        "candidate_sha": candidate_sha,
        "fixtures": evidence_fixtures,
        "safety": {
            "candidate_sha": candidate_sha,
            "checks": {},
            "blocked_reason": safety_blocker,
        },
        "read_bounds": read_bounds,
        "pager_runtime_bound": pager_runtime_bound,
        "grant_authority": {
            "candidate_sha": candidate_sha,
            "test": "v2_d08g_metadata_compaction_authority",
            "outcome": "passed",
            "metadata": metadata_grant_authority,
            "content_grant_revocation_denied": content_grant_revocation_denied,
        },
        "decode": {
            "candidate_sha": candidate_sha,
            "test": "v2_d08_decode_bounds",
            "workloads": {
                "sparse": {
                    "read_work": read_evidence.iter().find(|read| read.workload == "sparse"),
                    "peak_memory_bytes": null,
                    "page_reads": null,
                    "max_peak_memory_bytes": null,
                    "max_page_reads": null,
                    "approval_ref": null,
                },
                "continuous": {
                    "read_work": read_evidence
                        .iter()
                        .filter(|read| read.workload == "continuous")
                        .map(|read| &read.work)
                        .collect::<Vec<_>>(),
                    "peak_memory_bytes": null,
                    "page_reads": null,
                    "max_peak_memory_bytes": null,
                    "max_page_reads": null,
                    "approval_ref": null,
                },
            },
            "blocked_reason": decode_blocker,
        },
    });

    let mut profile_attestations = serde_json::Map::new();
    for profile in A06_PROFILES {
        if profile.name == "tool-heavy" {
            profile_attestations.insert(
                profile.name.to_owned(),
                json!({
                    "status": fixture_status,
                    "source_contract": {
                        "fixture": "tool-heavy",
                        "seed": SEED,
                        "source_ids": SOURCES,
                        "producer_records": profile.producer_records,
                        "observations": profile.observations,
                        "sessions": profile.sessions,
                        "mode": "tool-heavy",
                        "official_a01_logical_sha256": TOOL_HEAVY_A01_SHA256,
                    },
                    "format": {
                        "schema_version": 36,
                        "format_contract_version": format_version,
                        "format_marker": format_marker,
                        "fresh_composed_v5": archive_format_version == FORMAT_V5,
                        "archive_bytes_include_compactor_wallclock": true,
                    },
                    "logical_digests": {
                        "expected": expected_digest,
                        "baseline_v1": baseline_digest,
                        "archive_v5_tiered": archive_digest,
                        "all_equal": expected_digest == baseline_digest
                            && baseline_digest == archive_digest,
                    },
                    "compaction": {
                        "method": "history_compactor::compact_one_batch",
                        "calls_including_exhaustion_probes": compaction_calls,
                        "archived_records": archived_records,
                        "locator_rows": locator_rows,
                        "archived_locator_rows": archived_locators,
                        "remaining_hot_rows": hot_rows,
                        "exhausted": archived_records == profile.observations
                            && hot_rows == 0,
                        "retention_unpruned": true,
                    },
                    "integrity_probes": {
                        "candidate_sha": candidate_sha,
                        "candidate_bound": candidate_sha.is_some(),
                        "compact_store_check_integrity": runner_probe_status,
                        "exact_replay_after_compaction": {
                            "runner_result": if exact_replay_after_compaction {
                                "passed"
                            } else {
                                "failed"
                            },
                            "candidate_bound": candidate_sha.is_some(),
                        },
                        "tiered_v1_logical_parity": runner_probe_status,
                        "wrong_access_domain_reads_no_block": {
                            "runner_result": privacy_probe,
                            "candidate_bound": candidate_sha.is_some(),
                        },
                        "corrupt_archive_block_rejected": {
                            "runner_result": if corrupt_probe { "passed" } else { "failed" },
                            "candidate_bound": candidate_sha.is_some(),
                        },
                        "replay_inventory": replay_rows,
                        "note": "These runner probes are not substitutes for candidate-bound named D07 Rust test outcomes.",
                    },
                    "footprint": {
                        "baseline_allocated_bytes": baseline_file.allocated_bytes,
                        "archive_allocated_bytes": archive_file.allocated_bytes,
                        "archive_to_baseline_ratio": ratio,
                        "ratio_ceiling": 0.30,
                        "ratio_passed": ratio_passed,
                        "baseline_raw_bytes": baseline_file.raw_bytes,
                        "archive_raw_bytes": archive_file.raw_bytes,
                        "archive_database_pages": {
                            "page_size": database_evidence.page_size,
                            "page_count": database_evidence.page_count,
                            "free_pages": database_evidence.free_pages,
                            "used_pages": database_evidence
                                .page_count
                                .saturating_sub(database_evidence.free_pages),
                        },
                        "overhead_attribution": {
                            "basis": "SQLite dbstat logical page bytes, already resident in the inventoried main database",
                            "database_sha256": main_digest,
                            "components": component_summary(&database_evidence),
                        },
                        "peak_compaction_disk_bytes": null,
                        "peak_compaction_disk_blocker": "no sampling/instrumentation around the D04 encoding/write phases",
                    },
                    "read_work": read_evidence,
                    "sql_page_work": {
                        "status": "BLOCKED",
                        "reason": "The reader reports exact completed-statement VM steps and pager cache hit+miss acquisitions, but not physical disk I/O, SQLite pages examined, sorter work, or process peak memory.",
                    },
                }),
            );
        } else {
            profile_attestations.insert(
                profile.name.to_owned(),
                json!({
                    "status": "BLOCKED",
                    "producer_records": profile.producer_records,
                    "observations": profile.observations,
                    "sessions": profile.sessions,
                    "kinds": profile.kinds,
                    "reason": profile.archive_blocker,
                    "note": "No smoke-size substitute or unconnected archive writer was used.",
                }),
            );
        }
    }

    let has_size_failure = fixture_status == "FAIL";
    let status = if has_size_failure { "FAIL" } else { "BLOCKED" };
    let attestation = json!({
        "schema": ATTESTATION_SCHEMA,
        "candidate_sha": candidate_sha,
        "status": status,
        "fixtures": profile_attestations,
        "safety_gate_status": "BLOCKED",
        "safety_blocker": safety_blocker,
        "decode_gate_status": "BLOCKED",
        "decode_blocker": decode_blocker,
        "sql_ordering_page_work_status": "BLOCKED",
        "checksums_path": "checksums.json",
        "evidence_path": "d08-evidence.json",
        "qualification_scope": qualification_scope(),
    });

    let evidence = json!({
        "schema": EVIDENCE_SCHEMA,
        "qualification_status": status,
        "candidate_sha": candidate_sha,
        "qualification_scope": qualification_scope(),
        "fixtures": evidence["fixtures"],
        "safety": evidence["safety"],
        "read_bounds": evidence["read_bounds"],
        "pager_runtime_bound": evidence["pager_runtime_bound"],
        "grant_authority": evidence["grant_authority"],
        "decode": evidence["decode"],
    });
    let _ = fs::remove_dir_all(&work_root);
    QualificationReport {
        status,
        evidence,
        attestation,
    }
}

fn admit_full_tool_heavy(
    baseline: &mut Store,
    archive: &mut CompactStore,
) -> (Vec<LogicalRecord>, ObservationBatch) {
    let mut expected = Vec::with_capacity(TOOL_RECORDS_PER_SOURCE * SOURCES.len());
    let mut last_batch = None;
    for source_id in SOURCES {
        let mut cursor: Option<String> = None;
        let mut start = 0usize;
        while start < TOOL_RECORDS_PER_SOURCE {
            let end = (start + ADMISSION_BATCH_RECORDS).min(TOOL_RECORDS_PER_SOURCE);
            let observations = (start..end).map(tool_observation).collect::<Vec<_>>();
            expected.extend(
                observations
                    .iter()
                    .map(|row| logical_record_from_stored(source_id, row)),
            );
            let batch = ObservationBatch::new_deterministic(
                source_id,
                cursor.clone(),
                end.to_string(),
                observations,
            )
            .expect("construct full A06 deterministic admission batch");
            let baseline_outcome = baseline
                .commit_batch(&batch)
                .expect("admit exact batch to matched V1 baseline");
            assert!(matches!(baseline_outcome, CommitOutcome::Committed { .. }));
            let archive_outcome = archive
                .admit_batch(&batch)
                .expect("admit exact batch to fresh composed compact-v5 candidate");
            assert!(
                matches!(archive_outcome, AdmissionOutcome::Committed { .. }),
                "fresh composed compact-v5 admission must not replay"
            );
            cursor = Some(end.to_string());
            start = end;
            last_batch = Some(batch);
        }
    }
    (
        expected,
        last_batch.expect("full fixture contains at least one batch"),
    )
}

fn tool_observation(number: usize) -> StoredObservation {
    let turn = number / 2;
    let salt = fixture_salt();
    let value = (salt + number as u64) % 4_093;
    let result = if number.is_multiple_of(2) {
        "started"
    } else if value.is_multiple_of(11) {
        "failed"
    } else {
        "succeeded"
    };
    let session_id = session_name(turn % TOOL_SESSIONS_PER_SOURCE);
    StoredObservation {
        event_id: format!("fixture-event-{number:09}"),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id),
            worker_id: turn
                .is_multiple_of(4)
                .then(|| format!("synthetic-worker-{}", turn % 3)),
            turn_id: Some(format!("turn-{turn:09}")),
            operation_id: Some(format!("operation-{turn:09}")),
        },
        observed_at_unix_ns: BASE_TIME_NS + u64::from(SEED) + (turn / 4) as u64,
        kind: ObservationKind::Tool {
            category: "other".to_owned(),
            result: result.to_owned(),
            operation: None,
        },
    }
}

fn fixture_salt() -> u64 {
    let digest = Sha256::digest(SEED.to_string().as_bytes());
    u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 prefix length"))
}

fn session_name(index: usize) -> String {
    format!("session-{index:04}")
}

fn a01_projection_digest(rows: &[LogicalRecord]) -> String {
    let mut ordered = rows.to_vec();
    ordered.sort_by(|left, right| {
        a01_source_order(&left.source_id)
            .cmp(&a01_source_order(&right.source_id))
            .then_with(|| left.event_id.as_bytes().cmp(right.event_id.as_bytes()))
            .then_with(|| left.revision.cmp(&right.revision))
    });

    let mut digest = Sha256::new();
    for row in ordered {
        let fact = json!([
            row.event_id,
            row.revision,
            row.observed_at_unix_ns,
            row.scope,
            row.session_id,
            row.worker_id,
            row.turn_id,
            row.operation_id,
            row.kind,
            null,
        ]);
        let encoded = serde_json::to_vec(&fact).expect("serialize canonical A01 fact");
        let owner = serde_json::to_vec(&row.source_id).expect("serialize canonical source ID");
        digest.update(b"[");
        digest.update(owner);
        digest.update(b",");
        digest.update(&encoded[1..]);
        digest.update(b"\n");
    }
    format!("{:x}", digest.finalize())
}

fn a01_source_order(source_id: &str) -> usize {
    SOURCES
        .iter()
        .position(|expected| *expected == source_id)
        .unwrap_or(SOURCES.len())
}

pub(crate) fn logical_record_from_stored(
    source_id: &str,
    row: &StoredObservation,
) -> LogicalRecord {
    LogicalRecord {
        source_id: source_id.to_owned(),
        event_id: row.event_id.clone(),
        revision: row.revision,
        observed_at_unix_ns: row.observed_at_unix_ns,
        scope: match row.identity.scope {
            StoredScope::Source => "source",
            StoredScope::Session => "session",
        },
        session_id: row.identity.session_id.clone(),
        worker_id: row.identity.worker_id.clone(),
        turn_id: row.identity.turn_id.clone(),
        operation_id: row.identity.operation_id.clone(),
        kind: serde_json::to_value(&row.kind).expect("serialize stored observation kind"),
    }
}

fn logical_record_from_observation(row: &Observation) -> LogicalRecord {
    LogicalRecord {
        source_id: row.harness_id.as_str().to_owned(),
        event_id: row.event_id.clone(),
        revision: row.revision,
        observed_at_unix_ns: row.observed_at_unix_ns,
        scope: if row.identity.session_id.is_some() {
            "session"
        } else {
            "source"
        },
        session_id: row.identity.session_id.clone(),
        worker_id: row.identity.worker_id.clone(),
        turn_id: row.identity.turn_id.clone(),
        operation_id: row.identity.operation_id.clone(),
        kind: serde_json::to_value(&row.kind).expect("serialize tiered observation kind"),
    }
}

fn logical_digest(rows: &[LogicalRecord]) -> String {
    let mut ordered = rows.to_vec();
    sort_logical_records(&mut ordered);
    let mut digest = Sha256::new();
    for row in ordered {
        digest.update(serde_json::to_vec(&row).expect("serialize logical record"));
        digest.update(b"\n");
    }
    format!("{:x}", digest.finalize())
}

fn sort_logical_records(rows: &mut [LogicalRecord]) {
    rows.sort_by(|left, right| {
        left.observed_at_unix_ns
            .cmp(&right.observed_at_unix_ns)
            .then_with(|| left.source_id.as_bytes().cmp(right.source_id.as_bytes()))
            .then_with(|| left.event_id.as_bytes().cmp(right.event_id.as_bytes()))
            .then_with(|| left.revision.cmp(&right.revision))
    });
}

fn assert_exact_logical_parity(label: &str, actual: &[LogicalRecord], expected: &[LogicalRecord]) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{label} row count differs from the full A06 input"
    );
    if let Some((index, (actual, expected))) = actual
        .iter()
        .zip(expected)
        .enumerate()
        .find(|(_, (actual, expected))| actual != expected)
    {
        panic!("{label} first differs at sorted row {index}: {actual:?} != {expected:?}");
    }
}

fn install_tool_grants(archive: &mut CompactStore) -> BTreeMap<String, CompactContentGrant> {
    assert_eq!(
        ContentKind::PiMcpDetail.observation_kind_name(),
        Some("tool"),
        "only use an exact existing content-grant mapping"
    );
    let mut grants = BTreeMap::new();
    for source_id in SOURCES {
        let fingerprint = grant_fingerprint(source_id);
        let scope = ContentGrantScope::new(
            ExtensionId::parse(source_id).expect("valid synthetic content-grant source"),
            ContentKind::PiMcpDetail,
            fingerprint,
        );
        let grant = archive
            .grant_evidence_content(&scope)
            .expect("persist typed synthetic content grant through the candidate API");
        grants.insert(source_id.to_owned(), grant);
    }
    grants
}

fn grant_fingerprint(source_id: &str) -> [u8; 32] {
    Sha256::digest(format!("d08:a06:tool-heavy:{source_id}").as_bytes()).into()
}

pub(crate) fn open_bridge_connection(path: &Path) -> Connection {
    let connection = Connection::open(path).expect("open isolated test-only D04 writer bridge");
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .expect("configure bridge busy timeout");
    connection
        .pragma_update(None, "wal_autocheckpoint", 0)
        .expect("disable bandwidth-neutral bridge autocheckpoint");
    connection
}

fn archive_format_version(archive: &CompactStore) -> i64 {
    let value: String = archive
        .diagnostic_connection()
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key='storage_format_version'",
            [],
            |row| row.get(0),
        )
        .expect("read compact-v5 format version");
    value
        .parse::<i64>()
        .expect("compact-v5 format version is an integer")
}

fn active_persisted_grant_nonce(
    connection: &Connection,
    source_id: &str,
    kind: &str,
    source_fingerprint: [u8; 32],
    epoch: i64,
    approval_fingerprint: [u8; 32],
) -> Result<[u8; 16], history_compactor::HistoryCompactionError> {
    let stored: Option<(Vec<u8>, i64, Vec<u8>, i64)> = connection
        .query_row(
            "SELECT source_fingerprint, epoch, nonce, enabled
             FROM agenturm_content_grants
             WHERE source_id=?1 AND kind=?2",
            params![source_id, kind],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .expect("query persisted test-only grant bridge");
    let Some((fingerprint, stored_epoch, nonce, enabled)) = stored else {
        return Err(history_compactor::HistoryCompactionError::GrantChanged);
    };
    if fingerprint.as_slice() != source_fingerprint || stored_epoch != epoch || enabled != 1 {
        return Err(history_compactor::HistoryCompactionError::GrantChanged);
    }
    let nonce: [u8; 16] = nonce
        .try_into()
        .map_err(|_| history_compactor::HistoryCompactionError::GrantChanged)?;
    let mut hash = Sha256::new();
    hash.update(b"agenturm-content-approval/1");
    hash.update(source_fingerprint);
    hash.update(epoch.to_be_bytes());
    hash.update(nonce);
    if hash.finalize().as_slice() != approval_fingerprint {
        return Err(history_compactor::HistoryCompactionError::GrantChanged);
    }
    Ok(nonce)
}

pub(crate) fn content_grant_authority(
    connection: &Connection,
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    session_id: Option<String>,
) -> Result<HistoryCompactionGrant, history_compactor::HistoryCompactionError> {
    if grant.scope() != scope {
        return Err(history_compactor::HistoryCompactionError::InvalidRequest(
            "content grant does not match the requested scope",
        ));
    }
    let target = ArchiveGrantTarget::from_content(scope.kind()).ok_or(
        history_compactor::HistoryCompactionError::InvalidRequest(
            "content grant kind has no exact archive target",
        ),
    )?;
    let nonce = active_persisted_grant_nonce(
        connection,
        scope.source_id().as_str(),
        target.grant_kind(),
        scope.source_fingerprint(),
        grant.epoch(),
        grant.binding_fingerprint(),
    )?;
    Ok(HistoryCompactionGrant {
        source_id: scope.source_id().as_str().to_owned(),
        session_id,
        target,
        source_fingerprint: scope.source_fingerprint(),
        epoch: grant.epoch(),
        nonce,
    })
}

pub(crate) fn metadata_grant_authority(
    connection: &Connection,
    grant: &MetadataGrant,
    session_id: Option<String>,
) -> Result<HistoryCompactionGrant, history_compactor::HistoryCompactionError> {
    let target = ArchiveGrantTarget::from_metadata(grant.scope().kind());
    let nonce = active_persisted_grant_nonce(
        connection,
        grant.scope().source_id().as_str(),
        target.grant_kind(),
        grant.scope().source_fingerprint(),
        grant.epoch(),
        grant.binding_fingerprint(),
    )?;
    Ok(HistoryCompactionGrant {
        source_id: grant.scope().source_id().as_str().to_owned(),
        session_id,
        target,
        source_fingerprint: grant.scope().source_fingerprint(),
        epoch: grant.epoch(),
        nonce,
    })
}

pub(crate) fn test_grant(
    connection: &Connection,
    source_id: &str,
    session_id: &str,
    grant: &CompactContentGrant,
) -> HistoryCompactionGrant {
    assert_eq!(grant.scope().source_id().as_str(), source_id);
    content_grant_authority(
        connection,
        grant.scope(),
        grant,
        Some(session_id.to_owned()),
    )
    .expect("derive compaction authority from the persisted typed content grant")
}

pub(crate) fn owner_for_grant(grant: &HistoryCompactionGrant) -> crate::EvidenceOwner {
    assert!(grant.epoch > 0, "grant epoch is positive");
    let mut hash = Sha256::new();
    hash.update(b"agenturm-content-approval/1");
    hash.update(grant.source_fingerprint);
    hash.update(grant.epoch.to_be_bytes());
    hash.update(grant.nonce);
    let access_domain = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    crate::EvidenceOwner::new(
        grant.source_id.clone(),
        grant.session_id.clone(),
        access_domain,
    )
    .expect("derive exact owner from the grant contract")
}

fn read_and_compare_tiered(
    archive: &CompactStore,
    archive_path: &Path,
    expected: &[LogicalRecord],
    grants: &BTreeMap<String, CompactContentGrant>,
) -> (Vec<LogicalRecord>, Vec<ReadEvidence>, Value) {
    let mut actual_rows = Vec::with_capacity(expected.len());
    let mut reads = Vec::with_capacity(2);
    for source_id in SOURCES {
        for session_index in 0..TOOL_SESSIONS_PER_SOURCE {
            let session_id = session_name(session_index);
            let grant = test_grant(
                archive.diagnostic_connection(),
                source_id,
                &session_id,
                grants.get(source_id).expect("source has a typed grant"),
            );
            let owner = owner_for_grant(&grant);
            let result = read_one_tiered_page(
                archive.diagnostic_connection(),
                TieredReadSpec {
                    source_id,
                    session_id: &session_id,
                    owners: std::slice::from_ref(&owner),
                    worker_filter: None,
                    turn_filter: None,
                    limit: 128,
                    before: None,
                    workload: "parity",
                },
            );
            assert_eq!(result.coverage, Coverage::Complete);
            assert!(!result.page.has_more);
            assert_eq!(result.page.observations.len(), 100);
            reads.push(ReadEvidence {
                workload: "parity",
                source_id: source_id.to_owned(),
                session_id: session_id.clone(),
                result_count: result.page.observations.len(),
                has_more: result.page.has_more,
                coverage: coverage_label(&result.coverage),
                work: result.work.into(),
            });
            actual_rows.extend(
                result
                    .page
                    .observations
                    .iter()
                    .map(logical_record_from_observation),
            );
        }
    }
    let expected_by_session = expected
        .iter()
        .filter(|row| {
            row.source_id == SOURCES[0] && row.session_id.as_deref() == Some("session-0000")
        })
        .count();
    assert_eq!(expected_by_session, 100);

    let sparse_source = SOURCES[0];
    let sparse_session = session_name(0);
    let sparse_grant = test_grant(
        archive.diagnostic_connection(),
        sparse_source,
        &sparse_session,
        grants
            .get(sparse_source)
            .expect("sparse source has a typed grant"),
    );
    let sparse_owner = owner_for_grant(&sparse_grant);
    let sparse_connection =
        Connection::open(archive_path).expect("open a fresh sparse-read connection");
    let sparse = read_one_tiered_page(
        &sparse_connection,
        TieredReadSpec {
            source_id: sparse_source,
            session_id: &sparse_session,
            owners: std::slice::from_ref(&sparse_owner),
            worker_filter: None,
            turn_filter: Some("turn-000000000"),
            limit: 16,
            before: None,
            workload: "sparse",
        },
    );
    let sparse_expected = expected
        .iter()
        .filter(|row| {
            row.source_id == sparse_source
                && row.session_id.as_deref() == Some(sparse_session.as_str())
                && row.turn_id.as_deref() == Some("turn-000000000")
        })
        .count();
    assert_eq!(sparse.page.observations.len(), sparse_expected);
    assert_eq!(sparse.coverage, Coverage::Complete);
    drop(sparse_connection);
    reads.push(ReadEvidence {
        workload: "sparse",
        source_id: sparse_source.to_owned(),
        session_id: sparse_session.clone(),
        result_count: sparse.page.observations.len(),
        has_more: sparse.page.has_more,
        coverage: coverage_label(&sparse.coverage),
        work: sparse.work.into(),
    });

    let continuous_connection =
        Connection::open(archive_path).expect("open a fresh continuous-read connection");
    let continuous = read_one_tiered_page(
        &continuous_connection,
        TieredReadSpec {
            source_id: sparse_source,
            session_id: &sparse_session,
            owners: std::slice::from_ref(&sparse_owner),
            worker_filter: None,
            turn_filter: None,
            limit: 16,
            before: None,
            workload: "continuous",
        },
    );
    assert_eq!(continuous.page.observations.len(), 16);
    assert!(continuous.page.has_more);
    assert_eq!(continuous.coverage, Coverage::Complete);
    drop(continuous_connection);
    reads.push(ReadEvidence {
        workload: "continuous",
        source_id: sparse_source.to_owned(),
        session_id: sparse_session.clone(),
        result_count: continuous.page.observations.len(),
        has_more: continuous.page.has_more,
        coverage: coverage_label(&continuous.coverage),
        work: continuous.work.into(),
    });

    let wrong_owner = crate::EvidenceOwner::new(
        sparse_source,
        Some(sparse_session.clone()),
        "synthetic-wrong-access-domain",
    )
    .expect("construct a deliberately unauthorized synthetic owner");
    let protected = read_one_tiered_page(
        archive.diagnostic_connection(),
        TieredReadSpec {
            source_id: sparse_source,
            session_id: &sparse_session,
            owners: std::slice::from_ref(&wrong_owner),
            worker_filter: None,
            turn_filter: None,
            limit: 128,
            before: None,
            workload: "probe",
        },
    );
    let privacy_passed = protected.page.observations.is_empty()
        && protected.work.block_reads == 0
        && protected.work.decoded_records == 0
        && protected.work.decoded_bytes == 0;
    assert!(
        privacy_passed,
        "wrong access domain must not disclose or decode archive blocks"
    );

    (
        actual_rows,
        reads,
        json!({
            "status": if privacy_passed { "passed" } else { "failed" },
            "unauthorized_results": protected.page.observations.len(),
            "unauthorized_block_reads": protected.work.block_reads,
            "unauthorized_decoded_records": protected.work.decoded_records,
        }),
    )
}

fn coverage_label(coverage: &Coverage) -> &'static str {
    match coverage {
        Coverage::Complete => "complete",
        Coverage::Incomplete { .. } => "incomplete",
    }
}

struct TieredReadSpec<'a> {
    source_id: &'a str,
    session_id: &'a str,
    owners: &'a [crate::EvidenceOwner],
    worker_filter: Option<&'a str>,
    turn_filter: Option<&'a str>,
    limit: usize,
    before: Option<&'a agenturm_kernel::ObservationPosition>,
    workload: &'static str,
}

fn read_one_tiered_page(
    connection: &Connection,
    spec: TieredReadSpec<'_>,
) -> tiered_history::TieredHistoryResult {
    let TieredReadSpec {
        source_id,
        session_id,
        owners,
        worker_filter,
        turn_filter,
        limit,
        before,
        workload,
    } = spec;
    let (max_locator_work_units, max_vm_steps, max_pager_page_acquisitions) = match workload {
        "sparse" => (
            SPARSE_LOCATOR_LIMIT,
            VM_STEP_LIMIT,
            SPARSE_PAGER_ACQUISITION_LIMIT,
        ),
        "continuous" => (
            CONTINUOUS_LOCATOR_LIMIT,
            VM_STEP_LIMIT,
            CONTINUOUS_PAGER_ACQUISITION_LIMIT,
        ),
        "parity" | "probe" => (100_000, 1_000_000, 1_000_000),
        _ => panic!("unknown D08 read workload {workload}"),
    };
    let transaction = connection
        .unchecked_transaction()
        .expect("start one tiered history read snapshot");
    let (snapshot_id, history_watermark) =
        crate::v2_projections::resolve_snapshot(&transaction, None)
            .expect("resolve compact snapshot in the caller-owned transaction");
    let query = TieredHistoryQuery {
        limit,
        snapshot_id: Some(snapshot_id),
        source_id: Some(source_id),
        session_id: Some(session_id),
        turn_id: turn_filter,
        worker_filter: worker_filter.map(Some),
        before,
        authorized_owners: owners,
        latest_revision_only: true,
        budgets: ReadBudgets {
            max_decoded_records: 512,
            max_decoded_bytes: 1024 * 1024,
            max_block_reads: 8,
            max_candidate_keys: DEFAULT_CANDIDATE_KEYS,
            max_locator_work_units: Some(max_locator_work_units),
            max_vm_steps: Some(max_vm_steps),
            max_pager_page_acquisitions: Some(max_pager_page_acquisitions),
        },
    };
    let result = tiered_history::query_v5_in(
        &transaction,
        &query,
        ResolvedCompactSnapshot {
            snapshot_id,
            history_watermark,
        },
        |_| true,
    )
    .unwrap_or_else(|error| {
        panic!("read {workload} bounded tiered-history page for {source_id}/{session_id}: {error}")
    });
    transaction.commit().expect("close tiered read snapshot");
    result
}

fn read_bounds_evidence(
    reads: &[ReadEvidence],
    candidate_sha: Option<&str>,
    owner_cap_probe: &Value,
) -> Value {
    let workload_evidence =
        |workload: &str, max_locator_work_units: usize, max_pager_page_acquisitions: u64| {
            let samples = reads
                .iter()
                .filter(|read| read.workload == workload)
                .collect::<Vec<_>>();
            assert!(
                !samples.is_empty(),
                "D08 must include at least one {workload} read sample"
            );
            let max_by = |select: fn(&ReadWorkEvidence) -> u64| {
                samples
                    .iter()
                    .map(|read| select(&read.work))
                    .max()
                    .unwrap_or_default()
            };
            let max_locator = samples
                .iter()
                .map(|read| read.work.locator_work_units)
                .max()
                .unwrap_or_default();
            json!({
                "locator_work_units": max_locator,
                "max_locator_work_units": max_locator_work_units,
                "sqlite_vm_steps": max_by(|work| work.sqlite_vm_steps),
                "max_sqlite_vm_steps": VM_STEP_LIMIT,
                "completed_sql_statements": max_by(|work| work.completed_sql_statements),
                "progress_callbacks": max_by(|work| work.progress_callbacks),
                "pager_page_acquisitions": max_by(|work| work.pager_page_acquisitions),
                "pager_cache_misses": max_by(|work| work.pager_cache_misses),
                "max_pager_page_acquisitions": max_pager_page_acquisitions,
                "pager_page_acquisition_overshoot": max_by(
                    |work| work.pager_page_acquisition_overshoot
                ),
                "coverage": if samples.iter().all(|read| read.coverage == "complete") {
                    "complete"
                } else {
                    "incomplete"
                },
                "approval_ref": APPROVAL_REF,
                "sample_count": samples.len(),
                "maximum_decoded_uncompressed_bytes_diagnostic": samples
                    .iter()
                    .map(|read| read.work.decoded_bytes)
                    .max()
                    .unwrap_or_default(),
            })
        };
    json!({
        "candidate_sha": candidate_sha,
        "test": "v2_d08_bounded_read",
        "owner_cap_test": "v2_d08_owner_cap_and_nullable_cursor_plans_are_bounded",
        "max_authorized_owners": 256,
        "owner_cap_outcome": if owner_cap_probe["passed"] == true {
            "passed"
        } else {
            "failed"
        },
        "owner_cap_probe": owner_cap_probe,
        "workloads": {
            "sparse": workload_evidence(
                "sparse",
                SPARSE_LOCATOR_LIMIT,
                SPARSE_PAGER_ACQUISITION_LIMIT,
            ),
            "continuous": workload_evidence(
                "continuous",
                CONTINUOUS_LOCATOR_LIMIT,
                CONTINUOUS_PAGER_ACQUISITION_LIMIT,
            ),
        },
    })
}

fn owner_cap_and_nullable_cursor_probe(
    archive: &CompactStore,
    grants: &BTreeMap<String, CompactContentGrant>,
) -> Value {
    let active_grant = grants
        .get(SOURCES[0])
        .expect("owner-cap probe source grant exists");
    let session_id = session_name(0);
    let active_authority = test_grant(
        archive.diagnostic_connection(),
        SOURCES[0],
        &session_id,
        active_grant,
    );
    let mut owners = vec![owner_for_grant(&active_authority)];
    owners.extend((0..255).map(|index| {
        crate::EvidenceOwner::new(
            format!("fixture.owner-{index:04}"),
            Some("session-a".to_owned()),
            format!("d08-owner-cap-domain-{index:04}"),
        )
        .expect("construct bounded synthetic owner")
    }));

    let read_with = |authorized_owners: &[crate::EvidenceOwner]| {
        let transaction = archive
            .diagnostic_connection()
            .unchecked_transaction()
            .expect("begin candidate-bound owner-cap probe");
        let (snapshot_id, history_watermark) =
            crate::v2_projections::resolve_snapshot(&transaction, None)
                .expect("resolve one V5 snapshot for owner-cap probe");
        let query = TieredHistoryQuery {
            limit: 10,
            snapshot_id: Some(snapshot_id),
            source_id: None,
            session_id: None,
            turn_id: None,
            worker_filter: None,
            before: None,
            authorized_owners,
            latest_revision_only: false,
            budgets: ReadBudgets {
                max_decoded_records: 512,
                max_decoded_bytes: 1024 * 1024,
                max_block_reads: 8,
                max_candidate_keys: DEFAULT_CANDIDATE_KEYS,
                max_locator_work_units: Some(10_000),
                max_vm_steps: Some(1_000_000),
                max_pager_page_acquisitions: Some(100_000),
            },
        };
        let result = tiered_history::query_v5_in(
            &transaction,
            &query,
            ResolvedCompactSnapshot {
                snapshot_id,
                history_watermark,
            },
            |_| true,
        );
        transaction
            .commit()
            .expect("finish owner-cap probe snapshot");
        result
    };

    let at_cap = read_with(&owners).expect("256 authorized owners are accepted");
    assert_eq!(at_cap.coverage, Coverage::Complete);
    assert!(
        at_cap
            .page
            .observations
            .iter()
            .any(|row| row.event_id.starts_with("fixture-event-")),
        "the exact active owner must still return its archived records"
    );
    owners.push(
        crate::EvidenceOwner::new(
            "fixture.owner-over-cap",
            Some("session-a".to_owned()),
            "d08-owner-cap-overflow",
        )
        .expect("construct 257th bounded synthetic owner"),
    );
    let over_cap = read_with(&owners);
    assert!(
        matches!(
            over_cap,
            Err(tiered_history::TieredHistoryError::Invalid(
                "authorized owner count exceeds its bound"
            ))
        ),
        "257 owners are rejected before V5 stream materialization"
    );

    for session in [None, Some("session-0000")] {
        for with_cursor in [false, true] {
            let cursor_clause = if with_cursor {
                " AND (locator.observed_at_unix_ns, locator.event_id COLLATE BINARY,
                        locator.revision) < (?3, ?4 COLLATE BINARY, ?5)"
            } else {
                ""
            };
            let sql = format!(
                "EXPLAIN QUERY PLAN
                 SELECT locator.event_id, source.source_id
                 FROM agenturm_v4_observation_locators AS locator
                 JOIN agenturm_v2_source_keys AS source
                   ON source.source_key=locator.source_key
                 WHERE locator.source_key=?1
                   AND locator.session_id IS ?2
                   AND locator.state IN ('hot', 'archive')
                   {cursor_clause}
                 ORDER BY locator.observed_at_unix_ns DESC,
                          locator.event_id COLLATE BINARY DESC,
                          locator.revision DESC
                 LIMIT 1"
            );
            let mut bindings = vec![
                SqlValue::Integer(1),
                session.map_or(SqlValue::Null, |value| SqlValue::Text(value.to_owned())),
            ];
            if with_cursor {
                bindings.extend([
                    SqlValue::Integer(100),
                    SqlValue::Text("cursor-event".to_owned()),
                    SqlValue::Integer(0),
                ]);
            }
            let plan = archive
                .diagnostic_connection()
                .prepare(&sql)
                .expect("prepare V5 nullable owner/cursor plan")
                .query_map(params_from_iter(bindings.iter().cloned()), |row| {
                    row.get::<_, String>(3)
                })
                .expect("explain V5 nullable owner/cursor plan")
                .collect::<rusqlite::Result<Vec<_>>>()
                .expect("collect V5 nullable owner/cursor plan");
            let details = plan.join("\n").to_ascii_uppercase();
            assert!(
                details.contains("AGENTURM_V5_ACTIVE_LOCATORS_BY_OWNER_TIME"),
                "session={session:?} cursor={with_cursor}: {details}"
            );
            assert!(
                !details.contains("TEMP B-TREE"),
                "session={session:?} cursor={with_cursor}: {details}"
            );
        }
    }

    json!({
        "passed": true,
        "accepted_owners": 256,
        "rejected_owners": 257,
        "nullable_cursor_plan_variants": 4,
        "ordered_index": "agenturm_v5_active_locators_by_owner_time",
    })
}

pub(super) fn metadata_grant_authority_probe(path: &Path) -> Value {
    let mut archive =
        CompactStore::create_fresh_v5(path).expect("create fresh V5 metadata-authority fixture");
    archive
        .diagnostic_connection()
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('read_incarnation', 'fedcba9876543210fedcba9876543210')",
            [],
        )
        .expect("install synthetic read incarnation");
    let source_id = "fixture.metadata";
    let session_id = "metadata-session";
    let scope = MetadataGrantScope::new(
        ExtensionId::parse(source_id).expect("valid synthetic metadata source"),
        MetadataGrantKind::Usage,
        Sha256::digest(b"d08:metadata-authority:fingerprint").into(),
    );
    let public_grant = archive
        .grant_evidence_metadata(&scope)
        .expect("persist typed V5 metadata grant through its public API");
    let observation = StoredObservation {
        event_id: "metadata-usage-0001".to_owned(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id.to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: 1,
        kind: ObservationKind::Usage {
            input_tokens: Some(11),
            output_tokens: Some(3),
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: Some(14),
        },
    };
    let batch = ObservationBatch::new_deterministic(
        source_id,
        None,
        "metadata-cursor-1",
        vec![observation],
    )
    .expect("construct one synthetic metadata observation");
    assert!(matches!(
        archive.admit_batch(&batch).expect("admit metadata fixture"),
        AdmissionOutcome::Committed { .. }
    ));
    let mut writer = open_bridge_connection(path);
    let authority = metadata_grant_authority(&writer, &public_grant, Some(session_id.to_owned()))
        .expect("derive authority from the active persisted metadata grant");
    let compacted = history_compactor::compact_one_batch(&mut writer, &authority, 1, None, &[])
        .expect("persisted typed metadata grant authorizes authentic D04 compaction");
    assert_eq!(compacted.archived_records, 1);
    assert!(compacted.committed);
    archive
        .check_integrity()
        .expect("V5 metadata-authorized archive passes integrity checks");

    assert!(
        archive
            .revoke_evidence_metadata(&scope)
            .expect("revoke exact persisted metadata grant")
    );
    let denied = history_compactor::compact_one_batch(&mut writer, &authority, 1, None, &[]);
    assert!(
        matches!(
            denied,
            Err(history_compactor::HistoryCompactionError::GrantChanged)
        ),
        "metadata grant revocation must deny another archive batch"
    );
    json!({
        "persisted_grant_authorized_archival": true,
        "archived_records": compacted.archived_records,
        "revocation_denied_archival": true,
    })
}

fn replay_inventory(connection: &Connection) -> Value {
    let tables = [
        "agenturm_ingest_receipts",
        "agenturm_history_batches",
        "agenturm_v3_replay_manifest",
        "agenturm_v3_replay_blocks",
        "agenturm_v3_replay_overflow",
    ];
    let mut counts = serde_json::Map::new();
    for table in tables {
        let exists: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )
            .expect("inspect known D06 table inventory");
        if exists {
            let count: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .expect("count D06 replay table rows");
            counts.insert(table.to_owned(), json!(count));
        }
    }
    Value::Object(counts)
}

pub(crate) fn checkpoint_and_close(connection: &Connection) -> bool {
    let (busy, log_frames, checkpointed_frames): (i64, i64, i64) = connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("truncate WAL before closing synthetic fixture");
    assert_eq!(busy, 0, "WAL checkpoint must not be busy");
    assert_eq!(
        log_frames, 0,
        "truncating checkpoint must leave no WAL frames"
    );
    assert_eq!(
        checkpointed_frames, 0,
        "truncating checkpoint must leave no checkpointed frames pending"
    );
    true
}

pub(crate) fn copy_sqlite_family(source_database: &Path, destination_database: &Path) {
    fs::copy(source_database, destination_database)
        .expect("copy closed synthetic SQLite database into its fixture layout");
    for suffix in ["-wal", "-shm", "-journal"] {
        let source = PathBuf::from(format!("{}{suffix}", source_database.display()));
        if source.exists() {
            fs::copy(
                &source,
                format!("{}{suffix}", destination_database.display()),
            )
            .expect("copy SQLite sidecar after all connections close");
        }
    }
}

pub(crate) fn assert_quiescent_sqlite_copy(database: &Path) {
    assert_empty_sidecar(database, "-wal", "WAL frames");
    assert_empty_sidecar(database, "-journal", "rollback journal");
}

fn assert_empty_sidecar(database: &Path, suffix: &str, label: &str) {
    let path = PathBuf::from(format!("{}{suffix}", database.display()));
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            assert!(metadata.is_file() && !metadata.file_type().is_symlink());
            assert_eq!(metadata.len(), 0, "sealed SQLite fixture contains {label}");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("inspect sealed SQLite sidecar {}: {error}", path.display()),
    }
}

fn inventory_layout(root: &Path) -> LayoutEvidence {
    let mut files = Vec::new();
    let mut raw_bytes = 0u64;
    let mut allocated_bytes = Some(0u64);
    let mut role_bytes = empty_role_bytes();
    collect_files(root, root, &mut files, &mut raw_bytes, &mut allocated_bytes);
    for item in &files {
        let totals = role_bytes
            .get_mut(item.role)
            .expect("file role is present in allocation map");
        totals.bytes = totals.bytes.saturating_add(item.bytes);
        if let Some(value) = item.allocated_bytes {
            totals.allocated_bytes = totals.allocated_bytes.saturating_add(value);
        } else {
            allocated_bytes = None;
        }
    }
    LayoutEvidence {
        raw_bytes,
        allocated_bytes,
        files,
        role_bytes,
    }
}

fn collect_files(
    root: &Path,
    current: &Path,
    files: &mut Vec<FileEvidence>,
    raw_bytes: &mut u64,
    allocated_bytes: &mut Option<u64>,
) {
    let mut entries = fs::read_dir(current)
        .expect("read sealed fixture layout")
        .map(|entry| entry.expect("read fixture directory entry").path())
        .collect::<Vec<_>>();
    entries.sort();
    for path in entries {
        let metadata = fs::symlink_metadata(&path).expect("inspect fixture file entry");
        assert!(
            !metadata.file_type().is_symlink(),
            "synthetic fixture layout cannot contain links"
        );
        if metadata.is_dir() {
            collect_files(root, &path, files, raw_bytes, allocated_bytes);
            continue;
        }
        assert!(metadata.is_file(), "fixture entries must be regular files");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                metadata.nlink(),
                1,
                "synthetic fixture layout cannot contain hard-link aliases"
            );
        }
        let relative = path
            .strip_prefix(root)
            .expect("fixture file is under its layout")
            .to_string_lossy()
            .replace('\\', "/");
        let role = file_role(&relative);
        let bytes = metadata.len();
        let allocated = allocated_file_bytes(&metadata);
        *raw_bytes = raw_bytes.saturating_add(bytes);
        if let Some(value) = allocated {
            if let Some(total) = allocated_bytes.as_mut() {
                *total = total.saturating_add(value);
            }
        } else {
            *allocated_bytes = None;
        }
        files.push(FileEvidence {
            path: relative,
            role,
            bytes,
            allocated_bytes: allocated,
            sha256: sha256_file(&path),
        });
    }
}

fn file_role(relative: &str) -> &'static str {
    if relative == "history.sqlite" {
        "main"
    } else if relative.ends_with("-wal") {
        "wal"
    } else if relative.ends_with("-shm") {
        "shm"
    } else if relative.ends_with("-journal") {
        "journal"
    } else {
        "other"
    }
}

fn empty_role_bytes() -> BTreeMap<&'static str, RoleBytes> {
    [
        "main",
        "wal",
        "shm",
        "journal",
        "index",
        "auxiliary",
        "replay",
        "blocks",
        "other",
    ]
    .into_iter()
    .map(|role| (role, RoleBytes::default()))
    .collect()
}

fn allocated_file_bytes(metadata: &fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(metadata.blocks().saturating_mul(512))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

fn inspect_database_copy(source: &Path, inspection_copy: &Path) -> DatabaseInspection {
    fs::copy(source, inspection_copy)
        .expect("copy only the sealed main database for read-only inspection");
    inspect_database(inspection_copy)
}

fn inspect_database(path: &Path) -> DatabaseInspection {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("read-only inspect sealed archive database");
    let page_size: i64 = connection
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .expect("read SQLite page size");
    let page_count: i64 = connection
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .expect("read SQLite page count");
    let free_pages: i64 = connection
        .pragma_query_value(None, "freelist_count", |row| row.get(0))
        .expect("read SQLite freelist count");
    let component_bytes: Option<BTreeMap<String, u64>> = (|| {
        let mut statement = connection
            .prepare("SELECT name, SUM(pgsize) FROM dbstat GROUP BY name")
            .ok()?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
            })
            .ok()?;
        let mut output = BTreeMap::new();
        for row in rows {
            let (name, bytes) = row.ok()?;
            output.insert(name, bytes);
        }
        Some(output)
    })();
    drop(connection);
    // This path is a private, main-database-only inspection copy. Any transient
    // SHM created by SQLite is outside the fixture layout being measured.
    remove_inspection_shm_sidecar(path);
    DatabaseInspection {
        page_size: u64::try_from(page_size).expect("SQLite page size is nonnegative"),
        page_count: u64::try_from(page_count).expect("SQLite page count is nonnegative"),
        free_pages: u64::try_from(free_pages).expect("SQLite free pages are nonnegative"),
        component_bytes,
    }
}

fn attribute_database(inspection: &DatabaseInspection, main_digest: &str) -> DatabaseEvidence {
    let components = ["locator", "replay", "blob"]
        .into_iter()
        .map(|component| {
            let bytes = inspection.component_bytes.as_ref().map(|items| {
                items
                    .iter()
                    .filter(|(name, _)| match component {
                        "locator" => {
                            name.starts_with("agenturm_v4_observation_locators")
                                || name.starts_with("d10_sources")
                                || name.starts_with("d10_batches")
                                || name.starts_with("d10_grants")
                                || name.starts_with("d14_meta")
                                || name.starts_with("d14_admitted_batches")
                                || name.starts_with("d14_hot_rows")
                                || name.starts_with("d14_directory")
                        }
                        "replay" => {
                            name.starts_with("agenturm_v3_replay_")
                                || name.starts_with("d14_compaction_journal")
                        }
                        "blob" => {
                            name.starts_with("agenturm_evidence_blocks")
                                || name.starts_with("d10_compact_blocks")
                                || name.starts_with("d14_payloads")
                        }
                        _ => false,
                    })
                    .map(|(_, bytes)| *bytes)
                    .sum()
            });
            (
                component,
                ComponentAttribution {
                    bytes,
                    database_sha256: main_digest.to_owned(),
                },
            )
        })
        .collect();
    DatabaseEvidence {
        page_size: inspection.page_size,
        page_count: inspection.page_count,
        free_pages: inspection.free_pages,
        components,
    }
}

fn remove_inspection_shm_sidecar(database: &Path) {
    let path = PathBuf::from(format!("{}-shm", database.display()));
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!(
            "remove read-only inspection sidecar {} after closing SQLite: {error}",
            path.display()
        ),
    }
}

fn component_summary(database: &DatabaseEvidence) -> Value {
    let mut result = serde_json::Map::new();
    for (name, component) in &database.components {
        result.insert(
            (*name).to_owned(),
            json!({
                "logical_page_bytes": component.bytes,
                "database_sha256": component.database_sha256,
                "included_in_total": component.bytes.is_some(),
            }),
        );
    }
    Value::Object(result)
}

fn overhead_accounting_json(
    total_allocated_bytes: Option<u64>,
    inventory: &LayoutEvidence,
    database: &DatabaseEvidence,
    database_sha256: &str,
) -> Value {
    let mut components = serde_json::Map::new();
    for (name, attribution) in &database.components {
        components.insert(
            (*name).to_owned(),
            json!({
                "bytes": attribution.bytes,
                "included_in_total": attribution.bytes.is_some(),
                "database_sha256": attribution.database_sha256,
            }),
        );
    }
    json!({
        "total_allocated_bytes": total_allocated_bytes,
        "components": components,
        "logical_sqlite": {
            "database_sha256": database_sha256,
            "page_size": database.page_size,
            "page_count": database.page_count,
            "free_pages": database.free_pages,
            "used_pages": database.page_count.saturating_sub(database.free_pages),
            "main_raw_bytes": inventory.files
                .iter()
                .find(|item| item.role == "main")
                .map(|item| item.bytes),
        },
    })
}

pub(crate) fn corrupt_block_is_rejected(archive: &Path, corrupt_path: &Path) -> bool {
    fs::copy(archive, corrupt_path).expect("copy only synthetic archive for corruption probe");
    let connection = Connection::open(corrupt_path).expect("open disposable corrupt probe");
    let changed = connection
        .execute(
            "UPDATE agenturm_evidence_blocks
                SET frame=zeroblob(length(frame))
              WHERE block_id=(SELECT MIN(block_id) FROM agenturm_evidence_blocks)",
            [],
        )
        .expect("tamper one synthetic archive frame in disposable copy");
    if changed != 1 {
        return false;
    }
    let (busy, _, _): (i64, i64, i64) = connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("checkpoint disposable corrupted probe");
    if busy != 0 {
        return false;
    }
    drop(connection);
    match CompactStore::open_existing(corrupt_path) {
        Ok(corrupt) => corrupt.check_integrity().is_err(),
        Err(_) => true,
    }
}

fn assert_corrupt_probe(corrupt_probe: bool) {
    assert!(
        corrupt_probe,
        "the D07 corrupt-block behavior must fail closed"
    );
}

pub(crate) fn sha256_file(path: &Path) -> String {
    let mut file = File::open(path).expect("open fixture file for SHA-256");
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .expect("read fixture file for SHA-256");
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    format!("{:x}", digest.finalize())
}

pub(crate) fn current_candidate_sha() -> Option<String> {
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
        .ok()?;
    if !status.status.success() || !status.stdout.is_empty() {
        return None;
    }
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(value)
}

fn reserve_output_root() -> PathBuf {
    let requested = env::var_os("AGENTURM_D08_OUTPUT_DIR")
        .map(PathBuf::from)
        .expect("set AGENTURM_D08_OUTPUT_DIR to a new output directory outside HOME");
    assert!(
        requested.is_absolute(),
        "D08 output directory must be absolute"
    );
    assert!(
        !requested
            .components()
            .any(|component| component == Component::ParentDir),
        "D08 output directory cannot contain '..'"
    );
    let home = env::var_os("HOME")
        .and_then(|path| fs::canonicalize(path).ok())
        .expect("resolve HOME for synthetic-output safety");
    assert!(
        !requested.starts_with(&home),
        "D08 output directory must be outside HOME"
    );
    assert!(
        fs::symlink_metadata(&requested).is_err(),
        "refusing an existing D08 output directory"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let home_metadata = fs::metadata(&home).expect("inspect HOME ownership");
        validate_output_parent(
            requested.parent().expect("absolute output has a parent"),
            home_metadata.uid(),
            home_metadata.gid(),
        );
    }
    #[cfg(not(unix))]
    validate_output_parent(requested.parent().expect("absolute output has a parent"));
    create_private_dir(&requested);
    requested
}

#[cfg(unix)]
fn validate_output_parent(parent: &Path, operator_uid: u32, operator_gid: u32) {
    use std::os::unix::fs::MetadataExt;

    let mut current = PathBuf::new();
    for component in parent.components() {
        current.push(component.as_os_str());
        let metadata =
            fs::symlink_metadata(&current).expect("D08 output ancestors must already exist");
        assert!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "D08 output ancestor must be a real directory: {}",
            current.display()
        );
        let mode = metadata.mode();
        let trusted_operator_group =
            mode & 0o002 == 0 && mode & 0o020 != 0 && metadata.gid() == operator_gid;
        assert!(
            mode & 0o022 == 0
                || mode & 0o1000 != 0
                || (metadata.uid() == operator_uid && trusted_operator_group),
            "D08 output ancestor is group/world writable without trusted ownership: {}",
            current.display()
        );
    }
}

#[cfg(not(unix))]
fn validate_output_parent(parent: &Path) {
    let mut current = PathBuf::new();
    for component in parent.components() {
        current.push(component.as_os_str());
        let metadata =
            fs::symlink_metadata(&current).expect("D08 output ancestors must already exist");
        assert!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "D08 output ancestor must be a real directory: {}",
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
            .unwrap_or_else(|error| panic!("create private directory {}: {error}", path.display()));
    }
    #[cfg(not(unix))]
    fs::create_dir(path)
        .unwrap_or_else(|error| panic!("create directory {}: {error}", path.display()));
}

pub(super) fn temporary_d08_dir(label: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "agenturm-d08-{label}-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir(&root).expect("create isolated synthetic D08 test directory");
    root
}

pub(crate) fn write_json(path: &Path, value: &Value) {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .expect("create fresh qualification report");
    serde_json::to_writer_pretty(&mut file, value).expect("serialize qualification report");
    file.write_all(b"\n")
        .expect("terminate qualification report");
    file.sync_all().expect("flush qualification report");
}

pub(crate) fn checksum_manifest(output_root: &Path) -> Value {
    let mut files = Vec::new();
    let mut collect = |path: &Path| {
        if path
            .file_name()
            .is_some_and(|name| name == "checksums.json")
        {
            return;
        }
        if !path.is_file() {
            return;
        }
        let relative = path
            .strip_prefix(output_root)
            .expect("manifest file is under output root")
            .to_string_lossy()
            .replace('\\', "/");
        let metadata = fs::metadata(path).expect("inspect manifest file");
        files.push(json!({
            "path": relative,
            "bytes": metadata.len(),
            "sha256": sha256_file(path),
            "allocated_bytes": allocated_file_bytes(&metadata),
        }));
    };
    collect_tree(output_root, &mut collect);
    files.sort_by(|left, right| {
        left["path"]
            .as_str()
            .unwrap_or_default()
            .cmp(right["path"].as_str().unwrap_or_default())
    });
    json!({
        "schema": "agenturm-storage-v2-d08-checksums/1",
        "files": files,
        "manifest_self_hash": "omitted to avoid recursive checksum",
    })
}

fn collect_tree(current: &Path, collect: &mut impl FnMut(&Path)) {
    let mut entries = fs::read_dir(current)
        .expect("read output directory for checksum manifest")
        .map(|entry| entry.expect("read output directory entry").path())
        .collect::<Vec<_>>();
    entries.sort();
    for path in entries {
        let metadata = fs::symlink_metadata(&path).expect("inspect output tree entry");
        assert!(
            !metadata.file_type().is_symlink(),
            "qualification output cannot contain symlinks"
        );
        if metadata.is_dir() {
            collect_tree(&path, collect);
        } else if metadata.is_file() {
            collect(&path);
        }
    }
}

pub(crate) fn d14_layout_json(root: &Path) -> Value {
    serde_json::to_value(inventory_layout(root)).expect("serialize D14 layout evidence")
}

pub(crate) fn d14_attribution_json(database: &Path, inspection_copy: &Path) -> Value {
    let main_sha = sha256_file(database);
    let inspection = inspect_database_copy(database, inspection_copy);
    let main_raw_bytes = fs::metadata(inspection_copy)
        .ok()
        .map(|metadata| metadata.len());
    let attributed = attribute_database(&inspection, &main_sha);
    let _ = fs::remove_file(inspection_copy);
    let components = attributed
        .components
        .iter()
        .map(|(name, component)| {
            (
                (*name).to_owned(),
                json!({
                    "bytes": component.bytes,
                    "included_in_total": component.bytes.is_some(),
                    "database_sha256": component.database_sha256,
                }),
            )
        })
        .collect::<serde_json::Map<String, Value>>();
    json!({
        "database_sha256": main_sha,
        "page_size": attributed.page_size,
        "page_count": attributed.page_count,
        "free_pages": attributed.free_pages,
        "used_pages": attributed.page_count.saturating_sub(attributed.free_pages),
        "main_raw_bytes": main_raw_bytes,
        "components": components,
    })
}

pub(crate) fn d14_u64_allocated(layout: &Value) -> Option<u64> {
    layout.get("allocated_bytes").and_then(Value::as_u64)
}
