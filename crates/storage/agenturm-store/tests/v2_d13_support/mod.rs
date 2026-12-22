//! Shared synthetic fixture builders for D13 runtime proof tests.
//!
//! Source modules are declared at each integration test crate root so their
//! `crate::...` paths remain intact; this child module only builds isolated
//! synthetic databases and holds the owner-approval ceiling constants.

#![allow(dead_code)]

use crate::evidence_blocks::{
    self, EvidenceOwner, EvidenceRecord, insert_prepared_evidence_records_in,
    prepare_evidence_records,
};
use crate::evidence_envelope::EvidenceEnvelopeV4;
use crate::evidence_locator;
use crate::tiered_history::{
    self, ReadBudgets, ResolvedCompactSnapshot, TieredHistoryQuery, query_in, query_v5_in,
};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationPosition,
    ReadSnapshot,
};
use rusqlite::{Connection, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Pinned owner approval for the measured V5 sparse/continuous ceilings.
pub const OWNER_APPROVAL: &str = "owner-approval-2026-12-22";
pub const APPROVED_SPARSE_LOCATOR_WORK_UNITS: usize = 536;
pub const APPROVED_CONTINUOUS_LOCATOR_WORK_UNITS: usize = 136;
pub const APPROVED_VM_STEPS: u64 = 65_536;
pub const APPROVED_SPARSE_MEASURED_PAGER_ACQUISITIONS: u64 = 4_096;
pub const APPROVED_CONTINUOUS_MEASURED_PAGER_ACQUISITIONS: u64 = 2_048;
pub const APPROVED_AUTHORIZED_OWNERS: usize = 256;

pub const DOMAIN: &str = "d13-test-domain";
pub const WORKER_A: &str = "worker-a";
pub const WORKER_B: &str = "worker-b";
pub const TURN_A: &str = "turn-a";
pub const SNAPSHOT: u64 = 20;
static UNIQUE: AtomicU64 = AtomicU64::new(0);

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> Self {
        let root = PathBuf::from("/tmp/opencode");
        fs::create_dir_all(&root).expect("create approved synthetic test root");
        Self(root.join(format!(
            "agenturm-v2-d13-{}-{}.sqlite",
            std::process::id(),
            UNIQUE.fetch_add(1, Ordering::Relaxed)
        )))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_file(self.0.with_extension("sqlite-wal"));
        let _ = fs::remove_file(self.0.with_extension("sqlite-shm"));
    }
}

pub fn owner(source: &str, session: &str) -> EvidenceOwner {
    EvidenceOwner::new(source, Some(session.to_owned()), DOMAIN).expect("valid synthetic owner")
}

pub fn owner_with_domain(source: &str, session: &str, domain: &str) -> EvidenceOwner {
    EvidenceOwner::new(source, Some(session.to_owned()), domain).expect("valid synthetic owner")
}

pub fn database() -> Connection {
    let connection = Connection::open_in_memory().expect("open synthetic D13 database");
    install_schema(&connection);
    add_source(&connection, 1, "harness.alpha", 1, "session-a");
    connection
}

pub fn database_at(path: &Path) -> Connection {
    let connection = Connection::open(path).expect("open file-backed synthetic D13 database");
    connection
        .execute_batch("PRAGMA journal_mode=WAL;")
        .expect("enable WAL for concurrent synthetic read");
    install_schema(&connection);
    add_source(&connection, 1, "harness.alpha", 1, "session-a");
    connection
}

pub fn install_schema(connection: &Connection) {
    connection
        .execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE agenturm_v2_source_keys (
                 source_key INTEGER PRIMARY KEY,
                 source_id BLOB NOT NULL UNIQUE
             );
             CREATE TABLE agenturm_v2_session_keys (
                 session_key INTEGER PRIMARY KEY,
                 source_key INTEGER NOT NULL,
                 session_id BLOB NOT NULL,
                 UNIQUE(source_key, session_id)
             );
             CREATE TABLE agenturm_history_batches (
                 sequence INTEGER PRIMARY KEY,
                 request_id TEXT NOT NULL UNIQUE
             );
             CREATE TABLE agenturm_ingest_receipts (
                 request_id TEXT PRIMARY KEY NOT NULL,
                 source_id TEXT NOT NULL
             );
             CREATE TABLE agenturm_observations (
                 source_key INTEGER NOT NULL,
                 event_id TEXT NOT NULL COLLATE BINARY,
                 revision INTEGER NOT NULL,
                 history_sequence INTEGER NOT NULL,
                 event_digest BLOB NOT NULL,
                 scope TEXT NOT NULL,
                 session_key INTEGER,
                 worker_id TEXT,
                 turn_id TEXT,
                 operation_id TEXT,
                 observed_at_unix_ns INTEGER NOT NULL,
                 kind_json TEXT NOT NULL,
                 kind_code INTEGER NOT NULL,
                 state_code INTEGER,
                 PRIMARY KEY(source_key, event_id, revision)
             );",
        )
        .expect("install synthetic compact schema");
    connection
        .execute_batch(evidence_blocks::SCHEMA_FRAGMENT)
        .expect("install D02 evidence schema");
    connection
        .execute_batch(evidence_locator::SCHEMA_FRAGMENT)
        .expect("install v4 locator schema");
    connection
        .execute_batch(
            "CREATE TABLE agenturm_store_meta (
                 key TEXT PRIMARY KEY NOT NULL,
                 value TEXT NOT NULL
             );
             CREATE TABLE agenturm_retention_state (
                 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                 cutoff_unix_ns INTEGER NOT NULL,
                 snapshot_offset INTEGER NOT NULL,
                 minimum_snapshot_id INTEGER NOT NULL
             );
             INSERT INTO agenturm_store_meta(key, value)
                 VALUES ('read_incarnation', '0123456789abcdef0123456789abcdef');
             INSERT INTO agenturm_retention_state
                 (singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id)
                 VALUES (1, 0, 0, 0);",
        )
        .expect("install synthetic snapshot metadata");
}

pub fn add_source(
    connection: &Connection,
    source_key: i64,
    source: &str,
    session_key: i64,
    session: &str,
) {
    connection
        .execute(
            "INSERT INTO agenturm_v2_source_keys(source_key, source_id) VALUES (?1, ?2)",
            params![source_key, source.as_bytes()],
        )
        .expect("insert source key");
    connection
        .execute(
            "INSERT INTO agenturm_v2_session_keys(session_key, source_key, session_id)
             VALUES (?1, ?2, ?3)",
            params![session_key, source_key, session.as_bytes()],
        )
        .expect("insert session key");
}

#[allow(clippy::too_many_arguments)]
pub fn seed(
    connection: &Connection,
    source_key: i64,
    source: &str,
    session_key: i64,
    session: &str,
    event_id: &str,
    revision: u32,
    sequence: i64,
    time: u64,
    worker: Option<&str>,
    turn: Option<&str>,
    category: &str,
) {
    let kind = ObservationKind::Activity {
        category: category.to_owned(),
    };
    let kind_json = serde_json::to_string(&kind).expect("serialize synthetic kind");
    let event_digest: [u8; 32] =
        std::array::from_fn(|index| (sequence as u8).wrapping_add(index as u8));
    let request_id = format!("request-{sequence}");
    connection
        .execute(
            "INSERT OR IGNORE INTO agenturm_ingest_receipts(request_id,source_id)
             VALUES (?1,?2)",
            params![request_id, source],
        )
        .expect("insert synthetic receipt source");
    connection
        .execute(
            "INSERT OR IGNORE INTO agenturm_history_batches(sequence,request_id)
             VALUES (?1,?2)",
            params![sequence, request_id],
        )
        .expect("insert history sequence");
    connection
        .execute(
            "INSERT INTO agenturm_observations
             (source_key,event_id,revision,history_sequence,event_digest,scope,session_key,
              worker_id,turn_id,operation_id,observed_at_unix_ns,kind_json,kind_code,state_code)
             VALUES (?1,?2,?3,?4,?5,'session',?6,?7,?8,NULL,?9,?10,1,NULL)",
            params![
                source_key,
                event_id,
                i64::from(revision),
                sequence,
                event_digest.as_slice(),
                session_key,
                worker,
                turn,
                i64::try_from(time).expect("fixture timestamp fits SQLite"),
                kind_json,
            ],
        )
        .expect("insert hot observation");
    connection
        .execute(
            "INSERT INTO agenturm_v4_observation_locators
             (source_key,session_id,event_id,revision,history_sequence,event_digest,
              operation_id,observed_at_unix_ns,worker_id,turn_id,state,block_id,
              record_ordinal,record_digest)
             VALUES (?1,?2,?3,?4,?5,?6,NULL,?7,?8,?9,'hot',NULL,NULL,NULL)",
            params![
                source_key,
                session,
                event_id,
                i64::from(revision),
                sequence,
                event_digest.as_slice(),
                i64::try_from(time).expect("fixture timestamp fits SQLite"),
                worker,
                turn,
            ],
        )
        .expect("insert hot locator");
}

pub fn observation(
    source: &str,
    event_id: &str,
    revision: u32,
    time: u64,
    category: &str,
    worker: Option<&str>,
    turn: Option<&str>,
) -> Observation {
    Observation {
        harness_id: ExtensionId::parse(source.to_owned()).expect("valid fixture source"),
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: agenturm_kernel::ObservationScope::Session,
            session_id: Some("session-a".to_owned()),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
            operation_id: None,
        },
        observed_at_unix_ns: time,
        kind: ObservationKind::Activity {
            category: category.to_owned(),
        },
    }
}

type ArchiveInputRow = (
    i64,
    Vec<u8>,
    i64,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    String,
);

pub fn archive(connection: &Connection, events: &[(&str, u32)]) {
    let transaction = connection
        .unchecked_transaction()
        .expect("begin synthetic compaction");
    let block_owner = owner("harness.alpha", "session-a");
    let mut envelopes = Vec::new();
    let mut locators = Vec::new();
    for (event_id, revision) in events {
        let row: ArchiveInputRow = transaction
            .query_row(
                "SELECT o.history_sequence,o.event_digest,o.observed_at_unix_ns,
                            o.worker_id,o.source_key,o.turn_id,o.operation_id,o.kind_json
                     FROM agenturm_observations AS o
                     WHERE o.source_key=1 AND o.event_id=?1 AND o.revision=?2",
                params![event_id, i64::from(*revision)],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                    ))
                },
            )
            .expect("read exact hot archive input");
        let event_digest: [u8; 32] = row.1.try_into().expect("32-byte event digest");
        let envelope = EvidenceEnvelopeV4 {
            history_sequence: u64::try_from(row.0).expect("positive sequence"),
            observed_at_unix_ns: u64::try_from(row.2).expect("nonnegative time"),
            event_id: (*event_id).to_owned(),
            revision: *revision,
            event_digest,
            worker_id: row.3,
            turn_id: row.5,
            operation_id: row.6,
            payload: row.7.into_bytes(),
        };
        let encoded = envelope.encode().expect("encode exact v4 envelope");
        envelopes.push(encoded.clone());
        locators.push((row.4, row.0, event_digest, row.2));
    }
    let records = envelopes
        .iter()
        .zip(events)
        .zip(locators.iter())
        .map(|((bytes, _), (_, _, _, timestamp))| {
            EvidenceRecord::new(
                block_owner.clone(),
                u64::try_from(*timestamp).expect("nonnegative time"),
                bytes.clone(),
            )
        })
        .collect::<Vec<_>>();
    let prepared = prepare_evidence_records(&records, 1000).expect("prepare synthetic block");
    let archived =
        insert_prepared_evidence_records_in(&transaction, prepared).expect("write synthetic block");
    for (assignment, ((event_id, revision), encoded)) in archived
        .assignments
        .iter()
        .zip(events.iter().zip(envelopes.iter()))
    {
        transaction
            .execute(
                "UPDATE agenturm_v4_observation_locators
                 SET state='archive',block_id=?4,record_ordinal=?5,record_digest=?6
                 WHERE source_key=1 AND event_id=?1 AND revision=?2 AND state='hot'",
                params![
                    event_id,
                    i64::from(*revision),
                    1,
                    assignment.block_id,
                    i64::try_from(assignment.slot).expect("small slot"),
                    evidence_locator::record_digest_for_envelope(encoded).as_slice(),
                ],
            )
            .expect("point locator at exact assigned block slot");
        transaction
            .execute(
                "DELETE FROM agenturm_observations
                 WHERE source_key=1 AND event_id=?1 AND revision=?2",
                params![event_id, i64::from(*revision)],
            )
            .expect("remove compacted hot copy");
    }
    transaction.commit().expect("commit synthetic compaction");
}

pub fn request<'a>(
    owners: &'a [EvidenceOwner],
    limit: usize,
    before: Option<&'a ObservationPosition>,
) -> TieredHistoryQuery<'a> {
    TieredHistoryQuery {
        limit,
        snapshot_id: None,
        source_id: None,
        session_id: None,
        turn_id: None,
        worker_filter: None,
        before,
        authorized_owners: owners,
        latest_revision_only: false,
        budgets: ReadBudgets::default(),
    }
}

pub fn page<F>(
    connection: &Connection,
    query: &TieredHistoryQuery<'_>,
    project: F,
) -> tiered_history::TieredHistoryResult
where
    F: Fn(&Observation) -> bool,
{
    let transaction = connection
        .unchecked_transaction()
        .expect("begin one synthetic compact snapshot");
    let resolved = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(SNAPSHOT, None),
        history_watermark: i64::try_from(SNAPSHOT).expect("small snapshot"),
    };
    let result = query_in(&transaction, query, resolved, project).expect("read tiered page");
    transaction.commit().expect("finish compact read");
    result
}

pub fn page_v5<F>(
    connection: &Connection,
    query: &TieredHistoryQuery<'_>,
    project: F,
) -> tiered_history::TieredHistoryResult
where
    F: Fn(&Observation) -> bool,
{
    page_v5_at(connection, query, SNAPSHOT as i64, project)
}

pub fn page_v5_at<F>(
    connection: &Connection,
    query: &TieredHistoryQuery<'_>,
    watermark: i64,
    project: F,
) -> tiered_history::TieredHistoryResult
where
    F: Fn(&Observation) -> bool,
{
    let transaction = connection
        .unchecked_transaction()
        .expect("begin one synthetic V5 compact snapshot");
    let resolved = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(u64::try_from(watermark).expect("positive snapshot"), None),
        history_watermark: watermark,
    };
    let result = query_v5_in(&transaction, query, resolved, project).expect("read V5 tiered page");
    transaction.commit().expect("finish V5 compact read");
    result
}

pub fn ids(result: &tiered_history::TieredHistoryResult) -> Vec<(String, String, u32)> {
    result
        .page
        .observations
        .iter()
        .map(|row| {
            (
                row.harness_id.as_str().to_owned(),
                row.event_id.clone(),
                row.revision,
            )
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PagerEnforcement {
    /// `sqlite3_progress_handler` plus DBSTATUS cache counters: sampled after
    /// page acquisition and unable to cap a single VM opcode exactly.
    SampledSqliteProgress,
    /// A test-only exact in-engine acquisition cap installed through SQLite's
    /// process-global `sqlite3_config(SQLITE_CONFIG_PCACHE2)` page-cache
    /// wrapper. Every `xFetch` past the cap is rejected before acquisition.
    /// This boundary is external test configuration, not production wiring.
    ExactInEngineAcquisitionCap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofVerdict {
    Pass,
    Blocked(&'static str),
}

impl ProofVerdict {
    pub fn is_pass(self) -> bool {
        matches!(self, Self::Pass)
    }
}

pub fn measured_ceiling_within(observed: u64, approved_ceiling: u64) -> bool {
    observed <= approved_ceiling
}

/// A measured ceiling never becomes a hard-bound PASS: only a mechanism that
/// observes every acquisition before it happens can close the hard-bound gate.
pub fn hard_pager_bound_verdict(
    enforcement: PagerEnforcement,
    maximum: u64,
    observed: u64,
    overshoot: u64,
) -> ProofVerdict {
    match enforcement {
        PagerEnforcement::ExactInEngineAcquisitionCap if observed <= maximum && overshoot == 0 => {
            ProofVerdict::Pass
        }
        PagerEnforcement::ExactInEngineAcquisitionCap => {
            ProofVerdict::Blocked("exact acquisition cap was exceeded")
        }
        PagerEnforcement::SampledSqliteProgress => ProofVerdict::Blocked(
            "SQLite progress sampling reads cache counters after acquisition; one VM opcode can overshoot the ceiling",
        ),
    }
}

/// Every SQLite page acquisition observed at a budget boundary must be
/// accounted by exact statement VM work; prepare/schema work that crosses a
/// boundary before any completed statement is unaccounted SQL work.
pub fn runtime_sql_accounting_closes(
    pager_acquisitions: u64,
    progress_callbacks: u64,
    completed_statements: u64,
    sqlite_vm_steps: u64,
    overshoot: u64,
    enforcement: PagerEnforcement,
) -> ProofVerdict {
    let pager_work = pager_acquisitions > 0 || progress_callbacks > 0;
    if pager_work && (completed_statements == 0 || sqlite_vm_steps == 0) {
        return ProofVerdict::Blocked(
            "SQL work occurred without exact completed-statement VM accounting",
        );
    }
    if overshoot > 0 {
        return ProofVerdict::Blocked("observed pager acquisition overshoot");
    }
    match enforcement {
        PagerEnforcement::SampledSqliteProgress => ProofVerdict::Blocked(
            "sampled SQLite progress cannot prove no unaccounted work inside a VM opcode",
        ),
        PagerEnforcement::ExactInEngineAcquisitionCap => ProofVerdict::Pass,
    }
}

/// Exact engine-level SQL accounting for one proven prewarmed read window.
/// Production `sqlite3_db_status` only counts attached pagers and traced
/// statements omit SQLite's internal schema-init SQL, so the proof closes only
/// when the schema was prewarmed before the window and every wrapped page
/// fetch is attributed to attached, lookup, or transient detached caches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExactRuntimeSqlAccounting {
    pub schema_prewarmed: bool,
    pub engine_fetch_attempts: u64,
    pub engine_page_grants: u64,
    pub engine_fetch_denials: u64,
    pub attached_page_grants: u64,
    pub attached_lookup_grants: u64,
    pub detached_grants: u64,
    pub caches_created: u64,
    pub caches_destroyed: u64,
    pub pager_acquisitions: u64,
    pub progress_callbacks: u64,
    pub completed_statements: u64,
    pub sqlite_vm_steps: u64,
    pub overshoot: u64,
    pub enforcement: PagerEnforcement,
}

pub fn exact_runtime_sql_accounting_verdict(accounting: ExactRuntimeSqlAccounting) -> ProofVerdict {
    match accounting.enforcement {
        PagerEnforcement::SampledSqliteProgress => {
            return ProofVerdict::Blocked(
                "sampled SQLite progress cannot prove no unaccounted work inside a VM opcode",
            );
        }
        PagerEnforcement::ExactInEngineAcquisitionCap => {}
    }
    if !accounting.schema_prewarmed {
        return ProofVerdict::Blocked(
            "SQLite schema initialization runs internal SQL before trace/profile accounting",
        );
    }
    if accounting.engine_fetch_denials > 0 {
        return ProofVerdict::Blocked("exact pager cap denied a page fetch");
    }
    if accounting.engine_fetch_attempts
        != accounting.engine_page_grants + accounting.engine_fetch_denials
    {
        return ProofVerdict::Blocked(
            "engine page-fetch attempts were not classified as grants or denials",
        );
    }
    if accounting.engine_page_grants
        != accounting.attached_page_grants
            + accounting.attached_lookup_grants
            + accounting.detached_grants
    {
        return ProofVerdict::Blocked(
            "engine page grants were not fully attributed to attached or transient caches",
        );
    }
    if accounting.pager_acquisitions != accounting.attached_page_grants {
        return ProofVerdict::Blocked(
            "DBSTATUS pager acquisitions do not match exact attached page grants",
        );
    }
    if accounting.caches_created != accounting.caches_destroyed {
        return ProofVerdict::Blocked(
            "transient SQLite page-cache lifecycle did not close within the window",
        );
    }
    if accounting.detached_grants > 0 && accounting.caches_created == 0 {
        return ProofVerdict::Blocked(
            "detached page grants occurred without a transient page cache",
        );
    }
    let pager_work = accounting.engine_page_grants > 0
        || accounting.pager_acquisitions > 0
        || accounting.progress_callbacks > 0;
    if pager_work && (accounting.completed_statements == 0 || accounting.sqlite_vm_steps == 0) {
        return ProofVerdict::Blocked(
            "SQL work occurred without exact completed-statement VM accounting",
        );
    }
    if accounting.engine_page_grants > 0 && accounting.progress_callbacks == 0 {
        return ProofVerdict::Blocked("pager work occurred without runtime progress callbacks");
    }
    if accounting.overshoot > 0 {
        return ProofVerdict::Blocked("observed pager acquisition overshoot");
    }
    ProofVerdict::Pass
}

/// Complete row-level fingerprint of the synthetic archive/locator tables,
/// snapshot metadata, retention state, and SQLite schema/index inventory.
/// Used to prove interrupted and resumed reads never advance source state.
pub fn database_state(connection: &Connection) -> Vec<String> {
    let queries = [
        "SELECT source_key, source_id FROM agenturm_v2_source_keys ORDER BY source_key",
        "SELECT session_key, source_key, session_id FROM agenturm_v2_session_keys ORDER BY session_key",
        "SELECT source_key, event_id, revision, history_sequence, event_digest, scope, session_key,
                worker_id, turn_id, operation_id, observed_at_unix_ns, kind_json, kind_code, state_code
         FROM agenturm_observations
         ORDER BY source_key, event_id, revision",
        "SELECT source_key, session_id, event_id, revision, history_sequence, event_digest,
                operation_id, observed_at_unix_ns, worker_id, turn_id, state, block_id,
                record_ordinal, record_digest
         FROM agenturm_v4_observation_locators
         ORDER BY source_key, event_id, revision",
        "SELECT block_id, source_id, session_id, access_domain, frame_version, codec_id,
                checksum, header_digest, record_count, uncompressed_len, compressed_len,
                first_observed_at_unix_ns, last_observed_at_unix_ns, archived_at_unix_ns, frame
         FROM agenturm_evidence_blocks
         ORDER BY block_id",
        "SELECT sequence, request_id FROM agenturm_history_batches ORDER BY sequence",
        "SELECT request_id, source_id FROM agenturm_ingest_receipts ORDER BY request_id",
        "SELECT key, value FROM agenturm_store_meta ORDER BY key",
        "SELECT singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
         FROM agenturm_retention_state
         ORDER BY singleton",
        "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name",
    ];
    let mut state = Vec::new();
    for sql in queries {
        let mut statement = connection
            .prepare(sql)
            .expect("prepare synthetic state fingerprint query");
        let columns = statement.column_count();
        let mut rows = statement.query([]).expect("query synthetic state");
        while let Some(row) = rows.next().expect("read synthetic state row") {
            let mut line = String::new();
            for index in 0..columns {
                let value: rusqlite::types::Value = row.get(index).expect("read state column");
                line.push_str(&format!("{value:?}|"));
            }
            state.push(line);
        }
        state.push("--table-end--".to_owned());
    }
    state
}

/// Approval state for numeric decode-memory ceilings. The codec caps payload
/// bytes, records, and frame bytes, but no owner approval exists for an
/// independently reviewed decoder allocation ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeMemoryApproval {
    Missing,
    Approved {
        max_peak_requested_bytes: u64,
        max_retained_requested_bytes: u64,
        max_stack_scratch_bytes: u64,
        max_process_peak_kib: u64,
    },
}

/// Numeric decode-memory approval remains missing: `owner-approval-2026-12-22`
/// approves locator, VM, measured-pager, and owner bounds only.
pub const DECODE_MEMORY_APPROVAL: DecodeMemoryApproval = DecodeMemoryApproval::Missing;
pub const DECODE_MEMORY_OWNER_DECISION_REQUIRED: &str = "owner approval of numeric limits for four decoder units: max_peak_requested_bytes, max_retained_requested_bytes, max_stack_scratch_bytes, max_process_peak_kib";

pub fn decode_memory_verdict(
    approval: DecodeMemoryApproval,
    measured_peak_requested_bytes: u64,
    measured_retained_requested_bytes: u64,
    measured_stack_scratch_bytes: u64,
    measured_process_peak_kib: u64,
) -> ProofVerdict {
    match approval {
        DecodeMemoryApproval::Missing => ProofVerdict::Blocked(
            "no independently reviewed numeric decode-memory limit; measured allocation is not an approved ceiling",
        ),
        DecodeMemoryApproval::Approved {
            max_peak_requested_bytes,
            max_retained_requested_bytes,
            max_stack_scratch_bytes,
            max_process_peak_kib,
        } => {
            if measured_peak_requested_bytes <= max_peak_requested_bytes
                && measured_retained_requested_bytes <= max_retained_requested_bytes
                && measured_stack_scratch_bytes <= max_stack_scratch_bytes
                && measured_process_peak_kib <= max_process_peak_kib
            {
                ProofVerdict::Pass
            } else {
                ProofVerdict::Blocked(
                    "decoder allocation, stack scratch, or process peak exceeded the approved numeric limit",
                )
            }
        }
    }
}
