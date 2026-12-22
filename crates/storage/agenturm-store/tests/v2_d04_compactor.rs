//! Direct synthetic coverage for the dormant D04 compaction primitive.
//!
//! These tests intentionally include the owned modules instead of wiring D04
//! into `CompactStore`, ordinary history readers, or admission/replay dispatch.

#![allow(dead_code)]

#[path = "../src/evidence_blocks.rs"]
mod evidence_blocks;
#[path = "../src/evidence_codec.rs"]
mod evidence_codec;
#[path = "../src/evidence_envelope.rs"]
mod evidence_envelope;
#[path = "../src/history_compactor.rs"]
mod history_compactor;
#[path = "../src/v2_kind.rs"]
mod v2_kind;

use agenturm_kernel::ExtensionId;
use agenturm_store::{
    CompactStore, ContentGrantScope, ContentKind, MetadataGrantKind, ObservationBatch,
    ObservationIdentity, ObservationKind, StoredObservation, StoredScope,
};
use evidence_blocks::{EvidenceOwner, read_evidence_block_by_id_in};
use evidence_blocks::{
    EvidenceRecord, insert_prepared_evidence_records_in, prepare_evidence_records,
};
use evidence_envelope::EvidenceEnvelopeV4;
use history_compactor::{
    ArchiveGrantTarget, CompactionSnapshot, FaultPoint, HistoryCompactionError,
    HistoryCompactionGrant, MAX_COMPACTION_BATCH_BYTES, MAX_COMPACTION_BATCH_RECORDS, Phase,
    PinnedRevision, compact_one_batch, compact_one_batch_with_hook, test_faults,
};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const SOURCE: &str = "fixture.d04";
const SESSION_A: &str = "session-a";
const SESSION_B: &str = "session-b";
const KIND: &str = "codex.user_text";
const FINGERPRINT: [u8; 32] = [0x35; 32];
const NONCE: [u8; 16] = [0x44; 16];
const INCARNATION: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn v2_d04_archive_targets_keep_existing_content_kind_mappings() {
    let mappings = [
        (
            ContentKind::PiUserText,
            "pi.user_text",
            v2_kind::KIND_CODE_MESSAGE,
        ),
        (
            ContentKind::CodexUserText,
            "codex.user_text",
            v2_kind::KIND_CODE_MESSAGE,
        ),
        (
            ContentKind::ClaudeUserText,
            "claude.user_text",
            v2_kind::KIND_CODE_MESSAGE,
        ),
        (
            ContentKind::KiroUserText,
            "kiro.user_text",
            v2_kind::KIND_CODE_MESSAGE,
        ),
        (
            ContentKind::OpenCodeUserText,
            "opencode.user_text",
            v2_kind::KIND_CODE_MESSAGE,
        ),
        (
            ContentKind::CodexMcpPayload,
            "codex.mcp_payload",
            v2_kind::KIND_CODE_MCP_CALL,
        ),
        (
            ContentKind::ClaudeMcpPayload,
            "claude.mcp_payload",
            v2_kind::KIND_CODE_MCP_CALL,
        ),
        (
            ContentKind::CodexEditDetail,
            "codex.edit_detail",
            v2_kind::KIND_CODE_FILE_EDIT,
        ),
        (
            ContentKind::ClaudeEditDetail,
            "claude.edit_detail",
            v2_kind::KIND_CODE_FILE_EDIT,
        ),
        (
            ContentKind::PiEditDetail,
            "pi.edit_detail",
            v2_kind::KIND_CODE_FILE_CHANGE,
        ),
        (
            ContentKind::OpenCodeEditDetail,
            "opencode.edit_detail",
            v2_kind::KIND_CODE_FILE_CHANGE,
        ),
        (
            ContentKind::PiMcpDetail,
            "pi.mcp_payload",
            v2_kind::KIND_CODE_TOOL,
        ),
        (
            ContentKind::CodexCommandDetail,
            "codex.command_detail",
            v2_kind::KIND_CODE_TOOL,
        ),
    ];
    for (kind, stored_kind, observation_code) in mappings {
        let target = ArchiveGrantTarget::from_content(kind).expect("approved old archive target");
        assert_eq!(target.grant_kind(), stored_kind);
        assert_eq!(target.observation_kind_code(), observation_code);
    }
    for kind in [
        ContentKind::TelemetrySpanPayload,
        ContentKind::EvalResultDetail,
        ContentKind::TelemetryLogText,
    ] {
        assert_eq!(
            ArchiveGrantTarget::from_content(kind),
            None,
            "private-text kind {kind:?} is not metadata archive consent"
        );
    }
}

static UNIQUE: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let root = PathBuf::from("/tmp/opencode");
        fs::create_dir_all(&root).expect("create approved synthetic test root");
        let path = root.join(format!(
            "agenturm-v2-d04-{tag}-{}-{}",
            std::process::id(),
            UNIQUE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("create synthetic test directory");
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

fn grant(session_id: &str) -> HistoryCompactionGrant {
    HistoryCompactionGrant {
        source_id: SOURCE.to_owned(),
        session_id: Some(session_id.to_owned()),
        target: ArchiveGrantTarget::from_content(ContentKind::CodexUserText)
            .expect("user text has an exact archive target"),
        source_fingerprint: FINGERPRINT,
        epoch: 1,
        nonce: NONCE,
    }
}

fn access_domain(grant: &HistoryCompactionGrant) -> String {
    let mut hash = Sha256::new();
    hash.update(b"agenturm-content-approval/1");
    hash.update(grant.source_fingerprint);
    hash.update(grant.epoch.to_be_bytes());
    hash.update(grant.nonce);
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn v2_d04_d02_prepare_runs_before_writer_and_keeps_exact_input_assignments() {
    let mut connection = Connection::open_in_memory().expect("open D02 preparation fixture");
    connection
        .execute_batch(evidence_blocks::SCHEMA_FRAGMENT)
        .expect("install D02 schema");
    let owner_a = EvidenceOwner::new("fixture.a", Some("session-a".into()), "domain-a")
        .expect("valid owner A");
    let owner_b = EvidenceOwner::new("fixture.b", Some("session-b".into()), "domain-b")
        .expect("valid owner B");
    let records = [
        EvidenceRecord::new(owner_b.clone(), 20, b"record-b-0".to_vec()),
        EvidenceRecord::new(owner_a.clone(), 10, b"record-a".to_vec()),
        EvidenceRecord::new(owner_b.clone(), 30, b"record-b-1".to_vec()),
    ];

    let prepared = prepare_evidence_records(&records, 100).expect("prepare outside writer");
    assert!(connection.is_autocommit());
    let blocks_before_insert: i64 = connection
        .query_row("SELECT COUNT(*) FROM agenturm_evidence_blocks", [], |row| {
            row.get(0)
        })
        .expect("count blocks before prepared insert");
    assert_eq!(blocks_before_insert, 0, "preparation writes no blocks");

    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("begin writer transaction after preparation");
    let archived = insert_prepared_evidence_records_in(&transaction, prepared)
        .expect("insert already-prepared records");
    assert_eq!(archived.report.archived_records, records.len());
    assert_eq!(archived.assignments.len(), records.len());
    for (input_index, expected) in records.iter().enumerate() {
        let assignment = archived
            .assignments
            .iter()
            .find(|assignment| assignment.input_index == input_index)
            .expect("every prepared input has its exact assignment");
        let block =
            read_evidence_block_by_id_in(&transaction, &expected.owner, assignment.block_id)
                .expect("read exact inserted block");
        assert_eq!(
            block.records.get(assignment.slot),
            Some(&expected.bytes),
            "input {input_index} keeps its exact original block slot"
        );
    }
    transaction.commit().expect("commit prepared archive");
}

fn owner(grant: &HistoryCompactionGrant) -> EvidenceOwner {
    EvidenceOwner::new(
        grant.source_id.clone(),
        grant.session_id.clone(),
        access_domain(grant),
    )
    .expect("valid synthetic evidence owner")
}

fn open_fixture(path: &std::path::Path) -> Connection {
    let connection = Connection::open(path).expect("open synthetic database");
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
                 sequence INTEGER PRIMARY KEY
             );
             CREATE TABLE agenturm_store_meta (
                 key TEXT PRIMARY KEY NOT NULL,
                 value TEXT NOT NULL
             );
             CREATE TABLE agenturm_retention_state (
                 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                 cutoff_unix_ns INTEGER NOT NULL,
                 snapshot_offset INTEGER NOT NULL,
                 minimum_snapshot_id INTEGER NOT NULL
             );
             CREATE TABLE agenturm_content_grants (
                 source_id TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 source_fingerprint BLOB NOT NULL,
                 epoch INTEGER NOT NULL,
                 nonce BLOB NOT NULL,
                 enabled INTEGER NOT NULL,
                 PRIMARY KEY(source_id, kind)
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
             );
             CREATE TABLE agenturm_v4_observation_locators (
                 source_key INTEGER NOT NULL,
                 session_id TEXT,
                 event_id TEXT NOT NULL COLLATE BINARY,
                 revision INTEGER NOT NULL,
                 history_sequence INTEGER NOT NULL,
                 event_digest BLOB NOT NULL,
                 operation_id TEXT,
                 observed_at_unix_ns INTEGER NOT NULL,
                 worker_id TEXT,
                 turn_id TEXT,
                 state TEXT NOT NULL,
                 block_id INTEGER,
                 record_ordinal INTEGER,
                 record_digest BLOB,
                 PRIMARY KEY(source_key, event_id, revision)
             );",
        )
        .expect("install synthetic compact-v4 fixture schema");
    connection
        .execute_batch(evidence_blocks::SCHEMA_FRAGMENT)
        .expect("install synthetic D02 evidence schema");
    connection
        .execute(
            "INSERT INTO agenturm_v2_source_keys(source_key, source_id) VALUES (1, ?1)",
            [SOURCE.as_bytes()],
        )
        .expect("insert synthetic source key");
    connection
        .execute(
            "INSERT INTO agenturm_v2_session_keys(session_key, source_key, session_id)
             VALUES (1, 1, ?1), (2, 1, ?2)",
            params![SESSION_A.as_bytes(), SESSION_B.as_bytes()],
        )
        .expect("insert synthetic session keys");
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES ('read_incarnation', ?1)",
            [INCARNATION],
        )
        .expect("insert synthetic read incarnation");
    connection
        .execute(
            "INSERT INTO agenturm_retention_state
             (singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id)
             VALUES (1, 0, 0, 0)",
            [],
        )
        .expect("insert synthetic retention barrier");
    connection
        .execute(
            "INSERT INTO agenturm_content_grants
             (source_id, kind, source_fingerprint, epoch, nonce, enabled)
             VALUES (?1, ?2, ?3, 1, ?4, 1)",
            params![SOURCE, KIND, FINGERPRINT.as_slice(), NONCE.as_slice()],
        )
        .expect("insert synthetic content grant");
    connection
}

#[allow(clippy::too_many_arguments)]
fn seed_row(
    connection: &Connection,
    session_id: &str,
    event_id: &str,
    revision: u32,
    sequence: i64,
    observed_at: i64,
    kind_code: i64,
    state_code: Option<i64>,
    kind_json: &str,
) {
    let session_key = if session_id == SESSION_A { 1 } else { 2 };
    let digest: [u8; 32] = Sha256::digest(
        format!("{SOURCE}:{session_id}:{event_id}:{revision}:{sequence}:{kind_json}").as_bytes(),
    )
    .into();
    connection
        .execute(
            "INSERT OR IGNORE INTO agenturm_history_batches(sequence) VALUES (?1)",
            [sequence],
        )
        .expect("insert synthetic history sequence");
    connection
        .execute(
            "INSERT INTO agenturm_observations
             (source_key, event_id, revision, history_sequence, event_digest, scope,
              session_key, worker_id, turn_id, operation_id, observed_at_unix_ns,
              kind_json, kind_code, state_code)
             VALUES (1, ?1, ?2, ?3, ?4, 'session', ?5, 'worker-a', 'turn-a',
                     'operation-a', ?6, ?7, ?8, ?9)",
            params![
                event_id,
                i64::from(revision),
                sequence,
                digest.as_slice(),
                session_key,
                observed_at,
                kind_json,
                kind_code,
                state_code,
            ],
        )
        .expect("insert synthetic hot observation");
    connection
        .execute(
            "INSERT INTO agenturm_v4_observation_locators
             (source_key, session_id, event_id, revision, history_sequence,
              event_digest, operation_id, observed_at_unix_ns, worker_id, turn_id,
              state, block_id, record_ordinal, record_digest)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, 'operation-a', ?6, 'worker-a',
                     'turn-a', 'hot', NULL, NULL, NULL)",
            params![
                session_id,
                event_id,
                i64::from(revision),
                sequence,
                digest.as_slice(),
                observed_at,
            ],
        )
        .expect("insert synthetic hot locator");
}

fn seed_activity(connection: &Connection, session_id: &str, event_id: &str, sequence: i64) {
    seed_row(
        connection,
        session_id,
        event_id,
        0,
        sequence,
        10,
        1,
        None,
        r#"{"kind":"activity","category":"fixture"}"#,
    );
}

fn seed_message(connection: &Connection, session_id: &str, event_id: &str, sequence: i64) {
    seed_row(
        connection,
        session_id,
        event_id,
        0,
        sequence,
        10,
        11,
        None,
        r#"{"kind":"message","role":"user"}"#,
    );
}

fn seed_running(connection: &Connection, session_id: &str, event_id: &str, sequence: i64) {
    seed_lifecycle(connection, session_id, event_id, 0, sequence, 1, "running");
}

fn seed_lifecycle(
    connection: &Connection,
    session_id: &str,
    event_id: &str,
    revision: u32,
    sequence: i64,
    state_code: i64,
    state: &str,
) {
    seed_row(
        connection,
        session_id,
        event_id,
        revision,
        sequence,
        10,
        9,
        Some(state_code),
        &format!(r#"{{"kind":"lifecycle","state":"{state}"}}"#),
    );
}

fn visible_copy_count(connection: &Connection, event_id: &str, revision: u32) -> i64 {
    connection
        .query_row(
            "SELECT
                 (SELECT COUNT(*) FROM agenturm_observations
                  WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=?2)
               + (SELECT COUNT(*) FROM agenturm_v4_observation_locators
                  WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=?2
                    AND state='archive')",
            params![event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .expect("count hot-or-archived exact revision")
}

fn counts(connection: &Connection) -> (i64, i64, i64) {
    connection
        .query_row(
            "SELECT
                 (SELECT COUNT(*) FROM agenturm_observations),
                 (SELECT COUNT(*) FROM agenturm_v4_observation_locators
                  WHERE state='archive'),
                 (SELECT COUNT(*) FROM agenturm_evidence_blocks)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("count synthetic hot, archived and block rows")
}

fn assert_archived_payload(
    connection: &Connection,
    grant: &HistoryCompactionGrant,
    event_id: &str,
    revision: u32,
    expected_payload: &str,
) {
    let transaction = connection
        .unchecked_transaction()
        .expect("begin exact archive verification");
    let (block_id, ordinal, stored_digest): (i64, i64, Vec<u8>) = transaction
        .query_row(
            "SELECT block_id, record_ordinal, record_digest
             FROM agenturm_v4_observation_locators
             WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=?2
               AND state='archive'",
            params![event_id, i64::from(revision)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read exact archive locator assignment");
    let block = read_evidence_block_by_id_in(&transaction, &owner(grant), block_id)
        .expect("read exact D02 archive block");
    let encoded = block
        .records
        .get(usize::try_from(ordinal).expect("valid record ordinal"))
        .expect("locator ordinal exists");
    assert_eq!(
        stored_digest.as_slice(),
        Sha256::digest(encoded).as_slice(),
        "locator digest binds the exact encoded envelope bytes"
    );
    let envelope = EvidenceEnvelopeV4::decode(encoded).expect("decode exact v4 envelope");
    assert_eq!(envelope.event_id, event_id);
    assert_eq!(envelope.revision, revision);
    assert_eq!(envelope.payload, expected_payload.as_bytes());
    transaction.commit().expect("finish archive verification");
}

fn locator_counts(connection: &Connection) -> (i64, i64, i64) {
    connection
        .query_row(
            "SELECT COUNT(*),
                    SUM(CASE WHEN state='hot' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN state='archive' THEN 1 ELSE 0 END)
             FROM agenturm_v4_observation_locators",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("count all, hot and archived locators")
}

fn locator_state(connection: &Connection, event_id: &str, revision: u32) -> String {
    connection
        .query_row(
            "SELECT state FROM agenturm_v4_observation_locators
             WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=?2",
            params![event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .expect("read exact locator state")
}

/// The precommit locator is the one row a failed compaction must leave alone:
/// it still names the exact hot observation and carries no archive assignment.
/// Aggregate counts and payload text cannot prove those per-column invariants.
fn assert_precommit_locator_exact(connection: &Connection, event_id: &str, revision: u32) {
    let locator_rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators
             WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=?2",
            params![event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .expect("count exact precommit locator rows");
    assert_eq!(
        locator_rows, 1,
        "{event_id} revision {revision} keeps exactly one locator row"
    );
    let exact: bool = connection
        .query_row(
            "SELECT EXISTS(
                 SELECT 1
                 FROM agenturm_observations AS o
                 JOIN agenturm_v4_observation_locators AS l
                   ON l.source_key=o.source_key AND l.event_id=o.event_id COLLATE BINARY
                  AND l.revision=o.revision
                 LEFT JOIN agenturm_v2_session_keys AS session
                   ON session.source_key=o.source_key
                  AND session.session_key=o.session_key
                 WHERE o.source_key=1 AND o.event_id=?1 COLLATE BINARY AND o.revision=?2
                   AND l.state='hot'
                   AND l.session_id IS CAST(session.session_id AS TEXT)
                   AND l.history_sequence=o.history_sequence
                   AND l.event_digest=o.event_digest
                   AND l.operation_id IS o.operation_id
                   AND l.observed_at_unix_ns=o.observed_at_unix_ns
                   AND l.worker_id IS o.worker_id
                   AND l.turn_id IS o.turn_id
                   AND l.block_id IS NULL
                   AND l.record_ordinal IS NULL
                   AND l.record_digest IS NULL
             )",
            params![event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .expect("check exact precommit locator metadata");
    assert!(
        exact,
        "{event_id} revision {revision} locator must match its observation exactly \
         with no block assignment"
    );
}

fn hot_payloads(connection: &Connection, event_id: &str) -> Vec<String> {
    let mut statement = connection
        .prepare(
            "SELECT kind_json FROM agenturm_observations
             WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=0",
        )
        .expect("prepare exact hot payload query");
    statement
        .query_map([event_id], |row| row.get(0))
        .expect("query exact hot payload")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("read exact hot payload")
}

const CRASH_CHILD_ENV: &str = "AGENTURM_V2_D04_CRASH_POINT";
const CRASH_DB_ENV: &str = "AGENTURM_V2_D04_CRASH_DB";
const CRASH_BARRIER_ENV: &str = "AGENTURM_V2_D04_CRASH_BARRIER";
const CRASH_TEST_TIMEOUT: Duration = Duration::from_secs(10);

struct CrashBarrier {
    listener: TcpListener,
}

impl CrashBarrier {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind D04 crash barrier");
        listener
            .set_nonblocking(true)
            .expect("set D04 crash barrier nonblocking");
        Self { listener }
    }

    fn address(&self) -> String {
        self.listener
            .local_addr()
            .expect("read D04 crash barrier address")
            .to_string()
    }

    fn accept_phase(&self, child: &mut CrashChild) -> (TcpStream, String) {
        let deadline = Instant::now() + CRASH_TEST_TIMEOUT;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_read_timeout(Some(CRASH_TEST_TIMEOUT))
                        .expect("set D04 crash phase timeout");
                    let mut line = String::new();
                    BufReader::new(&stream)
                        .read_line(&mut line)
                        .expect("read D04 child crash phase");
                    return (stream, line.trim().to_owned());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Some(status) = child.child.try_wait().expect("check D04 crash child") {
                        child.reaped = true;
                        panic!("D04 child exited before crash checkpoint: {status}");
                    }
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for D04 child crash checkpoint"
                    );
                    std::thread::yield_now();
                }
                Err(error) => panic!("accept D04 child crash checkpoint: {error}"),
            }
        }
    }
}

struct CrashChild {
    child: Child,
    reaped: bool,
}

impl CrashChild {
    fn spawn(point: &str, database: &std::path::Path, barrier: &str) -> Self {
        let child = Command::new(std::env::current_exe().expect("locate D04 test executable"))
            .args([
                "--exact",
                "v2_d04_process_kill_recovers_exact_copy_at_every_phase",
                "--nocapture",
            ])
            .env(CRASH_CHILD_ENV, point)
            .env(CRASH_DB_ENV, database)
            .env(CRASH_BARRIER_ENV, barrier)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn D04 crash-test child");
        Self {
            child,
            reaped: false,
        }
    }

    fn kill_and_wait(&mut self) -> std::process::ExitStatus {
        let _ = self.child.kill();
        let status = self.child.wait().expect("reap killed D04 child");
        self.reaped = true;
        status
    }
}

impl Drop for CrashChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// A child that panics at or just after its checkpoint also exits unsuccessfully,
/// so `!success` alone would let that failure mode pose as a crash-recovery
/// kill. Require the termination signal the harness actually delivers.
#[cfg(unix)]
fn assert_child_forcibly_killed(phase: &str, status: &std::process::ExitStatus) {
    use std::os::unix::process::ExitStatusExt;
    // SIGKILL is 9 on every Unix target the workspace supports.
    assert_eq!(
        status.signal(),
        Some(9),
        "the child must be killed by SIGKILL at {phase}, got {status:?}"
    );
}

/// Windows termination is `TerminateProcess` with a nonzero exit code and is
/// not reported as a signal, so only rule out a clean exit there.
#[cfg(not(unix))]
fn assert_child_forcibly_killed(phase: &str, status: &std::process::ExitStatus) {
    assert!(
        !status.success(),
        "the child must be terminated at {phase}, got {status}"
    );
}

#[test]
fn v2_d04_grant_kind_limits_selection_to_its_observation_kind() {
    let scratch = Scratch::new("grant-kind-mixed");
    let mut writer = open_fixture(&scratch.db());
    seed_activity(&writer, SESSION_A, "wrong-activity", 1);
    seed_lifecycle(&writer, SESSION_A, "wrong-lifecycle", 0, 2, 2, "completed");
    seed_row(
        &writer,
        SESSION_A,
        "wrong-native-request",
        0,
        3,
        10,
        14,
        None,
        r#"{"kind":"native_request","method":"fixture"}"#,
    );
    seed_message(&writer, SESSION_A, "approved-message", 4);

    let outcome = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("compact only the observation kind covered by the grant");
    assert_eq!(outcome.selected_records, 1);
    assert_eq!(outcome.archived_records, 1);
    assert_eq!(locator_state(&writer, "approved-message", 0), "archive");
    for event_id in ["wrong-activity", "wrong-lifecycle", "wrong-native-request"] {
        assert_eq!(
            locator_state(&writer, event_id, 0),
            "hot",
            "grant kind must not archive {event_id}"
        );
    }

    let before = counts(&writer);
    let no_op = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("remaining wrong-kind observations are ineligible");
    assert_eq!(no_op.selected_records, 0);
    assert_eq!(no_op.archived_records, 0);
    assert!(!no_op.committed);
    assert_eq!(
        counts(&writer),
        before,
        "ineligible compaction is mutation-free"
    );
}

#[test]
fn v2_d04_ineligible_grant_kind_is_a_mutation_free_no_op() {
    let scratch = Scratch::new("grant-kind-ineligible");
    let mut writer = open_fixture(&scratch.db());
    seed_activity(&writer, SESSION_A, "wrong-activity", 1);
    seed_lifecycle(&writer, SESSION_A, "wrong-lifecycle", 0, 2, 2, "completed");
    seed_row(
        &writer,
        SESSION_A,
        "wrong-native-request",
        0,
        3,
        10,
        14,
        None,
        r#"{"kind":"native_request","method":"fixture"}"#,
    );
    let before = counts(&writer);

    let outcome = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("no observation matches the content grant kind");
    assert_eq!(outcome.selected_records, 0);
    assert_eq!(outcome.archived_records, 0);
    assert!(!outcome.committed);
    assert_eq!(counts(&writer), before);

    // Private-text grants have no typed archive target. A caller cannot pair
    // their durable string with a separate observation code.
    assert_eq!(
        ArchiveGrantTarget::from_content(ContentKind::TelemetryLogText),
        None
    );
    let mut unmapped_grant = grant(SESSION_A);
    unmapped_grant.target = ArchiveGrantTarget::from_metadata(MetadataGrantKind::Usage);
    assert!(matches!(
        compact_one_batch(&mut writer, &unmapped_grant, 100, None, &[]),
        Err(HistoryCompactionError::GrantChanged)
    ));
    assert_eq!(
        counts(&writer),
        before,
        "mismatched active grant fails closed"
    );
}

#[test]
fn v2_d04_archives_only_the_four_approved_metadata_targets_not_attached_text() {
    let scratch = Scratch::new("metadata-grants");
    let mut writer = open_fixture(&scratch.db());
    writer
        .execute_batch(
            "CREATE TABLE agenturm_telemetry_payloads (
                 source_id TEXT NOT NULL,
                 event_id TEXT NOT NULL,
                 payload_json TEXT NOT NULL
             );",
        )
        .expect("install separate attached-telemetry-text fixture");

    let targets = [
        (
            MetadataGrantKind::Usage,
            "usage",
            "usage-event",
            v2_kind::KIND_CODE_USAGE,
            r#"{"kind":"usage","input_tokens":11}"#,
        ),
        (
            MetadataGrantKind::TraceSpan,
            "trace_span",
            "trace-event",
            v2_kind::KIND_CODE_TRACE_SPAN,
            r#"{"kind":"trace_span","trace_id":"trace-a","span_id":"span-a"}"#,
        ),
        (
            MetadataGrantKind::MetricPoint,
            "metric_point",
            "metric-event",
            v2_kind::KIND_CODE_METRIC_POINT,
            r#"{"kind":"metric_point","value":2}"#,
        ),
        (
            MetadataGrantKind::TraceSpanSummary,
            "trace_span_summary",
            "summary-event",
            v2_kind::KIND_CODE_TRACE_SPAN_SUMMARY,
            r#"{"kind":"trace_span_summary","agent_run":true}"#,
        ),
    ];
    for (kind, stored_kind, _, kind_code, _) in targets {
        let target = ArchiveGrantTarget::from_metadata(kind);
        assert_eq!(target.grant_kind(), stored_kind);
        assert_eq!(target.observation_kind_code(), kind_code);
    }
    for (index, (_, grant_kind, event_id, kind_code, kind_json)) in targets.iter().enumerate() {
        writer
            .execute(
                "INSERT INTO agenturm_content_grants
                 (source_id, kind, source_fingerprint, epoch, nonce, enabled)
                 VALUES (?1, ?2, ?3, 1, ?4, 1)",
                params![SOURCE, grant_kind, FINGERPRINT.as_slice(), NONCE.as_slice()],
            )
            .expect("insert exact metadata grant");
        seed_row(
            &writer,
            SESSION_A,
            event_id,
            0,
            i64::try_from(index + 1).unwrap(),
            10,
            *kind_code,
            None,
            kind_json,
        );
    }
    // The full payload-heavy store keeps this sidecar text in its existing
    // table; metadata compaction must neither copy nor rewrite it.
    let attached_text = r#"{"input":"attached private input sentinel","output":"attached private output sentinel"}"#;
    writer
        .execute(
            "INSERT INTO agenturm_telemetry_payloads(source_id, event_id, payload_json)
             VALUES (?1, 'trace-event', ?2)",
            params![SOURCE, attached_text],
        )
        .expect("seed private text outside observation metadata");

    let unsupported_usage = [
        (
            "credit-usage-event",
            v2_kind::KIND_CODE_CREDIT_USAGE,
            r#"{"kind":"credit_usage","nanocredits":4}"#,
        ),
        (
            "reported-cost-event",
            v2_kind::KIND_CODE_REPORTED_COST,
            r#"{"kind":"reported_cost","currency":"USD","nanounits":5}"#,
        ),
        (
            "span-token-usage-event",
            v2_kind::KIND_CODE_SPAN_TOKEN_USAGE,
            r#"{"kind":"span_token_usage","input_tokens":6}"#,
        ),
    ];
    for (index, (event_id, kind_code, kind_json)) in unsupported_usage.iter().enumerate() {
        seed_row(
            &writer,
            SESSION_A,
            event_id,
            0,
            i64::try_from(index + 10).unwrap(),
            10,
            *kind_code,
            None,
            kind_json,
        );
    }

    for (kind, _, event_id, _, kind_json) in targets {
        let grant = HistoryCompactionGrant {
            source_id: SOURCE.to_owned(),
            session_id: Some(SESSION_A.to_owned()),
            target: ArchiveGrantTarget::from_metadata(kind),
            source_fingerprint: FINGERPRINT,
            epoch: 1,
            nonce: NONCE,
        };
        let outcome = compact_one_batch(&mut writer, &grant, 100, None, &[])
            .expect("archive exact approved metadata kind");
        assert_eq!(outcome.selected_records, 1);
        assert_eq!(outcome.archived_records, 1);
        assert_archived_payload(&writer, &grant, event_id, 0, kind_json);
    }

    for (event_id, _, _) in unsupported_usage {
        assert_eq!(
            locator_state(&writer, event_id, 0),
            "hot",
            "active Usage metadata grant must not archive unsupported row {event_id}"
        );
    }

    writer
        .execute(
            "INSERT INTO agenturm_content_grants
             (source_id, kind, source_fingerprint, epoch, nonce, enabled)
             VALUES (?1, 'telemetry.span_payload', ?2, 1, ?3, 1)",
            params![SOURCE, FINGERPRINT.as_slice(), NONCE.as_slice()],
        )
        .expect("seed existing private-text grant separately");
    assert!(ArchiveGrantTarget::from_content(ContentKind::TelemetrySpanPayload).is_none());
    let persisted_text: String = writer
        .query_row(
            "SELECT payload_json FROM agenturm_telemetry_payloads
             WHERE source_id=?1 AND event_id='trace-event'",
            [SOURCE],
            |row| row.get(0),
        )
        .expect("attached text remains in its separate table");
    assert_eq!(
        persisted_text, attached_text,
        "metadata grants leave the exact attached input/output bytes unchanged"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn v2_d04_real_v4_source_scope_compaction_preserves_locator_block_integrity() {
    let scratch = Scratch::new("real-v4-source-scope");
    let database = scratch.db();
    let source_scope = ContentGrantScope::new(
        ExtensionId::parse(SOURCE).expect("valid synthetic source"),
        ContentKind::CodexUserText,
        FINGERPRINT,
    );
    let mut compact =
        CompactStore::create_fresh_v4(&database).expect("create the real compact-v4 schema");
    let batch = ObservationBatch::new_deterministic(
        SOURCE,
        None,
        "cursor-v4-source",
        vec![
            StoredObservation {
                event_id: "source-diagnostic".to_owned(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Source,
                    session_id: None,
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 10,
                kind: ObservationKind::Diagnostic {
                    code: "possible_source_gap".to_owned(),
                    severity: "warning".to_owned(),
                },
            },
            StoredObservation {
                event_id: "session-message".to_owned(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-v4".to_owned()),
                    worker_id: None,
                    turn_id: Some("turn-v4".to_owned()),
                    operation_id: None,
                },
                observed_at_unix_ns: 10,
                kind: ObservationKind::Message {
                    role: "user".to_owned(),
                },
            },
        ],
    )
    .expect("build source- and session-scope observations");
    compact
        .admit_batch(&batch)
        .expect("admit through the compact-v4 admission path");
    compact
        .grant_evidence_content(&source_scope)
        .expect("grant the exact source content kind");

    let mut writer = Connection::open(&database).expect("open second v4 compaction connection");
    writer
        .execute_batch("PRAGMA foreign_keys=ON;")
        .expect("enable real-v4 foreign-key enforcement on compactor connection");
    writer
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('read_incarnation', ?1)",
            [INCARNATION],
        )
        .expect("seed the dormant compactor's read-snapshot fence metadata");
    let foreign_keys: i64 = writer
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .expect("read second-connection foreign-key setting");
    assert_eq!(foreign_keys, 1);
    let (epoch, nonce): (i64, Vec<u8>) = writer
        .query_row(
            "SELECT epoch, nonce FROM agenturm_content_grants
             WHERE source_id=?1 AND kind=?2 AND source_fingerprint=?3 AND enabled=1",
            params![SOURCE, KIND, FINGERPRINT.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read the exact enabled source grant");
    let grant = HistoryCompactionGrant {
        source_id: SOURCE.to_owned(),
        session_id: Some("session-v4".to_owned()),
        target: ArchiveGrantTarget::from_content(ContentKind::CodexUserText)
            .expect("user text has an exact archive target"),
        source_fingerprint: FINGERPRINT,
        epoch,
        nonce: nonce.try_into().expect("grant nonce has exact length"),
    };

    let result = compact_one_batch(&mut writer, &grant, 100, None, &[])
        .expect("compact admitted v4 history through the second connection");
    assert_eq!(result.selected_records, 1);
    assert_eq!(result.archived_records, 1);
    assert!(result.committed);
    let source_scope_assignment: (Option<String>, String) = writer
        .query_row(
            "SELECT session_id, state FROM agenturm_v4_observation_locators
             WHERE event_id='source-diagnostic' AND revision=0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read the source-scope locator");
    assert_eq!(source_scope_assignment, (None, "hot".to_owned()));
    let source_scope_grant = HistoryCompactionGrant {
        session_id: None,
        ..grant
    };
    let before_source_scope = counts(&writer);
    let source_scope = compact_one_batch(&mut writer, &source_scope_grant, 100, None, &[])
        .expect("source-scope compaction sees only source-scoped observations");
    assert_eq!(source_scope.selected_records, 0);
    assert_eq!(source_scope.archived_records, 0);
    assert!(!source_scope.committed);
    assert_eq!(counts(&writer), before_source_scope);

    drop(writer);
    drop(compact);
    let reopened =
        CompactStore::open_existing(&database).expect("reopen the real compact-v4 database");
    reopened
        .check_integrity()
        .expect("real v4 schema and archived evidence pass integrity checks");
    let verify = Connection::open(&database).expect("open readback for v4 one-to-one assertion");
    let (blocks, archive_locators, distinct_blocks, distinct_slots, block_records): (
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = verify
        .query_row(
            "SELECT
                 (SELECT COUNT(*) FROM agenturm_evidence_blocks),
                 (SELECT COUNT(*) FROM agenturm_v4_observation_locators
                  WHERE state='archive'),
                 (SELECT COUNT(DISTINCT block_id)
                  FROM agenturm_v4_observation_locators WHERE state='archive'),
                 (SELECT COUNT(DISTINCT printf('%lld:%lld', block_id, record_ordinal))
                  FROM agenturm_v4_observation_locators WHERE state='archive'),
                 (SELECT COALESCE(SUM(record_count), 0)
                  FROM agenturm_evidence_blocks)",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .expect("count real-v4 blocks and exact archive slots");
    assert_eq!(blocks, distinct_blocks, "every block has archive locators");
    assert_eq!(
        archive_locators, distinct_slots,
        "every archive slot is unique"
    );
    assert_eq!(
        block_records, archive_locators,
        "D02 records and archived locators are one-to-one"
    );
    let count_mismatched_blocks: i64 = verify
        .query_row(
            "SELECT COUNT(*) FROM agenturm_evidence_blocks AS block
             WHERE block.record_count <> (
                 SELECT COUNT(*) FROM agenturm_v4_observation_locators AS locator
                 WHERE locator.state='archive' AND locator.block_id=block.block_id
             )",
            [],
            |row| row.get(0),
        )
        .expect("check per-block locator coverage");
    assert_eq!(count_mismatched_blocks, 0);
}

#[test]
fn v2_d04_process_kill_recovers_exact_copy_at_every_phase() {
    let phases = [
        ("selection", FaultPoint::AfterSelection),
        ("encoding", FaultPoint::AfterEncoding),
        ("block-insert", FaultPoint::AfterBlockInsert),
        ("locator-update", FaultPoint::AfterLocatorUpdate),
        ("hot-delete", FaultPoint::AfterHotDelete),
        ("postcommit", FaultPoint::AfterCommit),
    ];
    let payload = r#"{"kind":"message","role":"user"}"#;

    if let Ok(child_phase) = std::env::var(CRASH_CHILD_ENV) {
        let point = phases
            .iter()
            .find_map(|(name, point)| (*name == child_phase).then_some(*point))
            .expect("known D04 crash child phase");
        let database =
            PathBuf::from(std::env::var_os(CRASH_DB_ENV).expect("D04 crash child database path"));
        let barrier = std::env::var(CRASH_BARRIER_ENV).expect("D04 crash child barrier address");
        let mut writer = Connection::open(database).expect("open D04 child writer");
        let _pause = test_faults::pause_at(point, barrier);
        let result = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[]);
        panic!("D04 child passed its {child_phase} crash checkpoint: {result:?}");
    }

    for (phase, point) in phases {
        let scratch = Scratch::new(&format!("kill-{phase}"));
        let database = scratch.db();
        let connection = open_fixture(&database);
        seed_message(&connection, SESSION_A, "event-killed", 1);
        drop(connection);

        let barrier = CrashBarrier::new();
        let mut child = CrashChild::spawn(phase, &database, &barrier.address());
        let (stream, observed_phase) = barrier.accept_phase(&mut child);
        assert_eq!(observed_phase, phase, "child reached requested phase");
        let status = child.kill_and_wait();
        drop(stream);
        assert_child_forcibly_killed(phase, &status);

        let reopened = Connection::open(&database).expect("reopen D04 database after child kill");
        assert_eq!(
            visible_copy_count(&reopened, "event-killed", 0),
            1,
            "{phase} kill must leave one canonical copy"
        );
        let (hot, archived, blocks) = counts(&reopened);
        let locator_counts = locator_counts(&reopened);
        if point == FaultPoint::AfterCommit {
            assert_eq!((hot, archived, blocks), (0, 1, 1));
            assert_eq!(locator_counts, (1, 0, 1));
            assert!(hot_payloads(&reopened, "event-killed").is_empty());
            assert_archived_payload(&reopened, &grant(SESSION_A), "event-killed", 0, payload);
        } else {
            assert_eq!((hot, archived, blocks), (1, 0, 0), "{phase} row counts");
            assert_eq!(locator_counts, (1, 1, 0), "{phase} locator counts");
            assert_precommit_locator_exact(&reopened, "event-killed", 0);
            assert_eq!(
                hot_payloads(&reopened, "event-killed"),
                vec![payload.to_owned()],
                "{phase} preserves the exact hot payload"
            );
        }
    }
}

#[test]
fn v2_d04_interrupt_keeps_one_exact_copy_across_reopen_at_every_phase() {
    let points = [
        FaultPoint::AfterSelection,
        FaultPoint::AfterEncoding,
        FaultPoint::AfterBlockInsert,
        FaultPoint::AfterLocatorUpdate,
        FaultPoint::AfterHotDelete,
        FaultPoint::AfterCommit,
    ];
    for point in points {
        let scratch = Scratch::new(&format!("interrupt-{point:?}"));
        let db = scratch.db();
        let connection = open_fixture(&db);
        seed_message(&connection, SESSION_A, "event-interrupt", 1);
        drop(connection);

        let mut writer = Connection::open(&db).expect("open synthetic writer");
        {
            let _fault = test_faults::install(point);
            assert!(
                matches!(
                    compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[]),
                    Err(HistoryCompactionError::InjectedFailure)
                ),
                "fault point {point:?} must interrupt compaction"
            );
        }
        drop(writer);

        let reopened = Connection::open(&db).expect("reopen after injected interruption");
        assert_eq!(
            visible_copy_count(&reopened, "event-interrupt", 0),
            1,
            "fault point {point:?} leaves exactly one hot-or-archived copy"
        );
        let (hot, archived, blocks) = counts(&reopened);
        if point == FaultPoint::AfterCommit {
            assert_eq!((hot, archived, blocks), (0, 1, 1));
            assert_archived_payload(
                &reopened,
                &grant(SESSION_A),
                "event-interrupt",
                0,
                r#"{"kind":"message","role":"user"}"#,
            );
        } else {
            assert_eq!((hot, archived, blocks), (1, 0, 0));
            assert_precommit_locator_exact(&reopened, "event-interrupt", 0);
        }
    }
}

#[test]
fn v2_d04_race_correction_prune_and_owner_change_invalidate_selected_work() {
    // A newer correction inserted after encoding makes the old revision
    // ineligible; no block, locator, or hot-row mutation may escape.
    let correction_scratch = Scratch::new("race-correction");
    let correction_db = correction_scratch.db();
    let mut writer = open_fixture(&correction_db);
    seed_message(&writer, SESSION_A, "event-race", 1);
    let racer = Connection::open(&correction_db).expect("open synthetic correction connection");
    let mut inserted = false;
    let result =
        compact_one_batch_with_hook(&mut writer, &grant(SESSION_A), 100, None, &[], |phase| {
            if phase == Phase::Encoding && !inserted {
                seed_row(
                    &racer,
                    SESSION_A,
                    "event-race",
                    1,
                    2,
                    20,
                    11,
                    None,
                    r#"{"kind":"message","role":"user"}"#,
                );
                inserted = true;
            }
        });
    assert!(matches!(
        result,
        Err(HistoryCompactionError::StaleCandidate)
    ));
    assert_eq!(counts(&writer), (2, 0, 0));
    assert_eq!(visible_copy_count(&writer, "event-race", 0), 1);
    assert_eq!(visible_copy_count(&writer, "event-race", 1), 1);

    // Retention-barrier advancement expires the selected snapshot before the
    // write transaction; the candidate is discarded without a partial block.
    let prune_scratch = Scratch::new("race-prune");
    let prune_db = prune_scratch.db();
    let mut writer = open_fixture(&prune_db);
    seed_message(&writer, SESSION_A, "event-prune", 1);
    let racer = Connection::open(&prune_db).expect("open synthetic prune connection");
    let mut pruned = false;
    let result =
        compact_one_batch_with_hook(&mut writer, &grant(SESSION_A), 100, None, &[], |phase| {
            if phase == Phase::Encoding && !pruned {
                racer
                    .execute(
                        "UPDATE agenturm_retention_state
                         SET snapshot_offset=1, minimum_snapshot_id=2
                         WHERE singleton=1",
                        [],
                    )
                    .expect("advance synthetic retention barrier");
                pruned = true;
            }
        });
    assert!(matches!(
        result,
        Err(HistoryCompactionError::SnapshotExpired)
    ));
    assert_eq!(counts(&writer), (1, 0, 0));

    // A row-level retention prune that retires the exact locator between
    // selection and `BEGIN IMMEDIATE` is also rejected as stale work.
    let pruned_row_scratch = Scratch::new("race-pruned-row");
    let pruned_row_db = pruned_row_scratch.db();
    let mut writer = open_fixture(&pruned_row_db);
    seed_message(&writer, SESSION_A, "event-pruned-row", 1);
    let racer = Connection::open(&pruned_row_db).expect("open synthetic row-prune connection");
    let mut row_pruned = false;
    let result =
        compact_one_batch_with_hook(&mut writer, &grant(SESSION_A), 100, None, &[], |phase| {
            if phase == Phase::Encoding && !row_pruned {
                racer
                    .execute(
                        "DELETE FROM agenturm_observations
                         WHERE source_key=1 AND event_id='event-pruned-row' AND revision=0",
                        [],
                    )
                    .expect("prune selected synthetic hot row");
                racer
                    .execute(
                        "UPDATE agenturm_v4_observation_locators SET state='retired'
                         WHERE source_key=1 AND event_id='event-pruned-row' AND revision=0",
                        [],
                    )
                    .expect("retire pruned synthetic locator");
                row_pruned = true;
            }
        });
    assert!(matches!(
        result,
        Err(HistoryCompactionError::StaleCandidate)
    ));
    assert_eq!(counts(&writer), (0, 0, 0));

    // Revoking or changing the exact owner marker after selection also fences
    // the transaction before any D02 rows are inserted.
    let grant_scratch = Scratch::new("race-grant");
    let grant_db = grant_scratch.db();
    let mut writer = open_fixture(&grant_db);
    seed_message(&writer, SESSION_A, "event-grant-race", 1);
    let racer = Connection::open(&grant_db).expect("open synthetic grant connection");
    let mut changed = false;
    let result =
        compact_one_batch_with_hook(&mut writer, &grant(SESSION_A), 100, None, &[], |phase| {
            if phase == Phase::Encoding && !changed {
                racer
                    .execute(
                        "UPDATE agenturm_content_grants SET enabled=0
                         WHERE source_id=?1 AND kind=?2",
                        params![SOURCE, KIND],
                    )
                    .expect("revoke synthetic grant");
                changed = true;
            }
        });
    assert!(matches!(result, Err(HistoryCompactionError::GrantChanged)));
    assert_eq!(counts(&writer), (1, 0, 0));
}

#[test]
fn v2_d04_yield_admission_commits_between_bounded_batches() {
    let scratch = Scratch::new("yield");
    let db = scratch.db();
    let mut writer = open_fixture(&db);
    for index in 0..(MAX_COMPACTION_BATCH_RECORDS + 2) {
        seed_message(
            &writer,
            SESSION_A,
            &format!("old-{index:03}"),
            i64::try_from(index + 1).expect("small sequence"),
        );
    }

    let first = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("compact first bounded batch");
    assert_eq!(first.selected_records, MAX_COMPACTION_BATCH_RECORDS);
    assert_eq!(first.archived_records, MAX_COMPACTION_BATCH_RECORDS);
    assert!(first.committed);
    assert_eq!(counts(&writer), (2, MAX_COMPACTION_BATCH_RECORDS as i64, 1));

    // A second admission connection commits while no compaction transaction is
    // open. The next batch sees both remaining cold rows and the new row.
    let admitter = Connection::open(&db).expect("open synthetic admission connection");
    seed_message(&admitter, SESSION_A, "pending-admission", 200);
    let second = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("compact after admission yielded between batches");
    assert_eq!(second.selected_records, 3);
    assert_eq!(second.archived_records, 3);
    assert!(second.committed);
    assert_eq!(
        counts(&writer),
        (0, MAX_COMPACTION_BATCH_RECORDS as i64 + 3, 2)
    );
    assert_eq!(visible_copy_count(&writer, "pending-admission", 0), 1);
}

#[test]
fn v2_d04_protected_pins_inflight_recent_grants_and_snapshot_are_not_moved() {
    let scratch = Scratch::new("protected");
    let db = scratch.db();
    let mut writer = open_fixture(&db);
    seed_message(&writer, SESSION_A, "eligible", 1);
    seed_message(&writer, SESSION_A, "pinned", 2);
    seed_message(&writer, SESSION_A, "recent", 3);
    writer
        .execute(
            "UPDATE agenturm_observations SET observed_at_unix_ns=1000
             WHERE event_id='recent'",
            [],
        )
        .expect("mark one synthetic event recent");
    writer
        .execute(
            "UPDATE agenturm_v4_observation_locators SET observed_at_unix_ns=1000
             WHERE event_id='recent'",
            [],
        )
        .expect("keep the recent locator exact");
    seed_running(&writer, SESSION_B, "running-work", 4);

    let pinned = [PinnedRevision {
        event_id: "pinned".to_owned(),
        revision: 0,
    }];
    let result = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &pinned)
        .expect("compact only unprotected cold records");
    assert_eq!(result.selected_records, 1);
    assert_eq!(result.archived_records, 1);
    assert_eq!(visible_copy_count(&writer, "eligible", 0), 1);
    assert_eq!(visible_copy_count(&writer, "pinned", 0), 1);
    assert_eq!(visible_copy_count(&writer, "recent", 0), 1);
    assert_eq!(visible_copy_count(&writer, "running-work", 0), 1);

    let running = compact_one_batch(&mut writer, &grant(SESSION_B), 100, None, &[])
        .expect("running work is protected");
    assert_eq!(running.selected_records, 0);
    assert_eq!(running.archived_records, 0);
    assert_eq!(visible_copy_count(&writer, "running-work", 0), 1);

    let wrong_snapshot = CompactionSnapshot {
        snapshot_id: 1,
        incarnation: "ffffffffffffffffffffffffffffffff".to_owned(),
    };
    assert!(matches!(
        compact_one_batch(
            &mut writer,
            &grant(SESSION_A),
            100,
            Some(&wrong_snapshot),
            &[],
        ),
        Err(HistoryCompactionError::SnapshotExpired)
    ));

    let mut wrong_grant = grant(SESSION_A);
    wrong_grant.nonce[0] ^= 0xff;
    assert!(matches!(
        compact_one_batch(&mut writer, &wrong_grant, 100, None, &[]),
        Err(HistoryCompactionError::GrantChanged)
    ));
}

#[test]
fn v2_d04_superseded_running_lifecycle_does_not_block_cold_message() {
    let scratch = Scratch::new("lifecycle-correction");
    let db = scratch.db();
    let mut writer = open_fixture(&db);
    seed_lifecycle(
        &writer,
        SESSION_A,
        "lifecycle-corrected",
        0,
        1,
        1,
        "running",
    );
    seed_lifecycle(
        &writer,
        SESSION_A,
        "lifecycle-corrected",
        1,
        2,
        2,
        "completed",
    );
    seed_message(&writer, SESSION_A, "activity-after-completion", 3);

    let result = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("compact after the lifecycle completion correction");
    assert_eq!(result.selected_records, 1);
    assert_eq!(result.archived_records, 1);
    assert!(result.committed);
    assert_eq!(
        visible_copy_count(&writer, "activity-after-completion", 0),
        1
    );
    assert_eq!(visible_copy_count(&writer, "lifecycle-corrected", 0), 1);
    assert_eq!(visible_copy_count(&writer, "lifecycle-corrected", 1), 1);
    assert_eq!(counts(&writer), (2, 1, 1));
    assert_eq!(locator_counts(&writer), (3, 2, 1));
    // Both lifecycle revisions stay hot because this grant only covers user
    // messages; the eligible message is archived without disturbing them.
    assert_eq!(
        locator_state(&writer, "lifecycle-corrected", 0),
        "hot",
        "the superseded running revision stays hot"
    );
    assert_precommit_locator_exact(&writer, "lifecycle-corrected", 0);
    assert_eq!(
        locator_state(&writer, "lifecycle-corrected", 1),
        "hot",
        "the completed revision stays hot under a user-text grant"
    );
    assert_archived_payload(
        &writer,
        &grant(SESSION_A),
        "activity-after-completion",
        0,
        r#"{"kind":"message","role":"user"}"#,
    );

    // A later cold message still commits while lifecycle rows remain outside
    // the grant's observation-kind scope.
    seed_message(&writer, SESSION_A, "activity-after-archive", 4);
    let second = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("compact a later cold message under the same grant");
    assert_eq!(second.selected_records, 1);
    assert_eq!(second.archived_records, 1);
    assert!(second.committed);
    assert_eq!(
        locator_state(&writer, "activity-after-archive", 0),
        "archive"
    );
    assert_archived_payload(
        &writer,
        &grant(SESSION_A),
        "activity-after-archive",
        0,
        r#"{"kind":"message","role":"user"}"#,
    );
    assert_eq!(
        locator_state(&writer, "lifecycle-corrected", 0),
        "hot",
        "the old running revision is never rewritten by the second batch"
    );
    assert_precommit_locator_exact(&writer, "lifecycle-corrected", 0);
    assert_eq!(
        locator_state(&writer, "lifecycle-corrected", 1),
        "hot",
        "the lifecycle correction is outside the user-text grant"
    );
    assert_eq!(counts(&writer), (2, 2, 2));
    assert_eq!(locator_counts(&writer), (4, 2, 2));
    assert_eq!(
        visible_copy_count(&writer, "activity-after-completion", 0),
        1
    );
    assert_eq!(visible_copy_count(&writer, "activity-after-archive", 0), 1);
    assert_eq!(visible_copy_count(&writer, "lifecycle-corrected", 0), 1);
    assert_eq!(visible_copy_count(&writer, "lifecycle-corrected", 1), 1);
}

#[test]
fn v2_d04_latest_running_or_paused_lifecycle_protects_session() {
    for (tag, state_code, state) in [("running", 1, "running"), ("paused", 5, "paused")] {
        let scratch = Scratch::new(&format!("latest-lifecycle-{tag}"));
        let db = scratch.db();
        let mut writer = open_fixture(&db);
        seed_lifecycle(
            &writer,
            SESSION_A,
            &format!("latest-{tag}"),
            0,
            1,
            state_code,
            state,
        );
        seed_message(&writer, SESSION_A, "activity-protected", 2);

        let result = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
            .expect("latest active lifecycle protects its session");
        assert_eq!(result.selected_records, 0, "latest {tag} lifecycle");
        assert_eq!(result.archived_records, 0, "latest {tag} lifecycle");
        assert!(!result.committed, "latest {tag} lifecycle");
        assert_eq!(counts(&writer), (2, 0, 0), "latest {tag} row counts");
        assert_eq!(locator_counts(&writer), (2, 2, 0), "latest {tag} locators");
        assert_eq!(visible_copy_count(&writer, &format!("latest-{tag}"), 0), 1);
        assert_eq!(visible_copy_count(&writer, "activity-protected", 0), 1);
        assert_precommit_locator_exact(&writer, &format!("latest-{tag}"), 0);
        assert_precommit_locator_exact(&writer, "activity-protected", 0);
    }
}

#[test]
fn v2_d04_lifecycle_admitted_during_encoding_rejects_selected_cold_message() {
    // A latest running or paused lifecycle event admitted after selection but
    // before the `BEGIN IMMEDIATE` revalidation makes the session ineligible.
    // The selected cold message must be discarded with no block, locator, or
    // hot-row mutation escaping, including for the row that caused the fence.
    for (tag, state_code, state) in [("running", 1, "running"), ("paused", 5, "paused")] {
        let activity_payload = r#"{"kind":"message","role":"user"}"#.to_owned();
        let activity_id = format!("activity-race-{tag}");
        let lifecycle_id = format!("lifecycle-race-{tag}");
        let lifecycle_payload = format!(r#"{{"kind":"lifecycle","state":"{state}"}}"#);

        // Control: without the concurrent admission this exact cold message is
        // selected and archived, so the race below cannot pass vacuously.
        let control_scratch = Scratch::new(&format!("lifecycle-race-control-{tag}"));
        let control_db = control_scratch.db();
        let mut control = open_fixture(&control_db);
        seed_message(&control, SESSION_A, &activity_id, 1);
        let eligible = compact_one_batch(&mut control, &grant(SESSION_A), 100, None, &[])
            .expect("compact eligible control message");
        assert_eq!(eligible.selected_records, 1, "control {tag} selection");
        assert_eq!(eligible.archived_records, 1, "control {tag} archive");

        let scratch = Scratch::new(&format!("lifecycle-race-{tag}"));
        let db = scratch.db();
        let mut writer = open_fixture(&db);
        seed_message(&writer, SESSION_A, &activity_id, 1);
        let racer = Connection::open(&db).expect("open synthetic lifecycle racer");
        let mut inserted = false;
        let result =
            compact_one_batch_with_hook(&mut writer, &grant(SESSION_A), 100, None, &[], |phase| {
                if phase == Phase::Encoding && !inserted {
                    seed_lifecycle(&racer, SESSION_A, &lifecycle_id, 0, 2, state_code, state);
                    inserted = true;
                }
            });
        assert!(
            matches!(result, Err(HistoryCompactionError::StaleCandidate)),
            "a latest {tag} lifecycle admitted during encoding must reject the candidate"
        );
        assert_eq!(
            counts(&writer),
            (2, 0, 0),
            "{tag} writes no block or archive row"
        );
        assert_eq!(
            locator_counts(&writer),
            (2, 2, 0),
            "{tag} leaves every locator hot"
        );
        assert_eq!(visible_copy_count(&writer, &activity_id, 0), 1);
        assert_eq!(visible_copy_count(&writer, &lifecycle_id, 0), 1);
        assert_precommit_locator_exact(&writer, &activity_id, 0);
        assert_precommit_locator_exact(&writer, &lifecycle_id, 0);
        assert_eq!(
            hot_payloads(&writer, &activity_id),
            vec![activity_payload],
            "{tag} preserves the exact selected hot payload"
        );
        assert_eq!(
            hot_payloads(&writer, &lifecycle_id),
            vec![lifecycle_payload],
            "{tag} keeps the admitted lifecycle row unchanged"
        );
    }
}

#[test]
fn v2_d04_batch_is_bounded_by_aggregate_envelope_bytes() {
    let scratch = Scratch::new("byte-bound");
    let db = scratch.db();
    let mut writer = open_fixture(&db);
    let large_payload = format!(
        r#"{{"kind":"message","role":"user","text":"{}"}}"#,
        "x".repeat(180_000)
    );
    seed_row(
        &writer,
        SESSION_A,
        "large-a",
        0,
        1,
        10,
        11,
        None,
        &large_payload,
    );
    seed_row(
        &writer,
        SESSION_A,
        "large-b",
        0,
        2,
        10,
        11,
        None,
        &large_payload,
    );
    seed_row(
        &writer,
        SESSION_A,
        "large-c",
        0,
        3,
        10,
        11,
        None,
        &large_payload,
    );
    let outcome = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("run aggregate-byte-bounded compaction");
    assert_eq!(outcome.selected_records, 2);
    assert_eq!(outcome.archived_records, 2);
    assert!(outcome.archived_records <= MAX_COMPACTION_BATCH_RECORDS);
    assert!(MAX_COMPACTION_BATCH_BYTES < i64::MAX as usize);
    assert_eq!(counts(&writer), (1, 2, 2));
}
