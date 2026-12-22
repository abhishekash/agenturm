//! Storage-level coverage for compact-v4 backup integrity and restore.
//!
//! The backup calls below assume explicit `CompactStore` bundle entry points.
//! Tier compaction remains deliberately unwired: these tests include the
//! dormant primitive just as the D04 integration test does.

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
use agenturm_kernel::{ObservationPage, ObservationQuery};
use agenturm_store::v2_receipts::AdmissionOutcome;
use agenturm_store::{
    CompactContentGrant, CompactStore, ContentGrantScope, ContentKind, EvidenceOwner,
    ObservationBatch, ObservationIdentity, ObservationKind, Store, StoreError, StoredObservation,
    StoredScope,
};
use history_compactor::{
    ArchiveGrantTarget, FaultPoint, HistoryCompactionGrant, compact_one_batch_with_hook,
    test_faults,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags, params};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const SOURCE: &str = "fixture.d07";
const SESSION: &str = "session-d07";
const KIND: &str = "codex.user_text";
const FINGERPRINT: [u8; 32] = [0x57; 32];
const INCARNATION: &str = "0123456789abcdef0123456789abcdef";
const HISTORY: &str = "history.sqlite";
const CHILD_PHASE_ENV: &str = "AGENTURM_V2_D07_PAUSE_POINT";
const CHILD_DB_ENV: &str = "AGENTURM_V2_D07_PAUSE_DB";
const CHILD_BARRIER_ENV: &str = "AGENTURM_V2_D07_PAUSE_BARRIER";
const CHILD_TIMEOUT: Duration = Duration::from_secs(10);

/// Keep compact bundle entry-point names in one place. Both take
/// path-in/path-out and return `Result<(), BackupError>`.
mod backup_api {
    use super::*;

    pub(super) fn backup(source: &Path, destination: &Path) -> Result<(), String> {
        CompactStore::backup_workspace_bundle_v4(source, destination)
            .map_err(|error| error.to_string())
    }

    pub(super) fn restore(archive: &Path, destination: &Path) -> Result<(), String> {
        CompactStore::restore_workspace_bundle_v4(archive, destination)
            .map_err(|error| error.to_string())
    }
}

static UNIQUE: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let root = PathBuf::from("/tmp/opencode");
        fs::create_dir_all(&root).expect("create approved synthetic test root");
        let path = root.join(format!(
            "agenturm-v2-d07-{tag}-{}-{}",
            std::process::id(),
            UNIQUE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("create synthetic test directory");
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join(HISTORY)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct V4Fixture {
    scratch: Scratch,
    database: PathBuf,
    scope: ContentGrantScope,
    active_grant: CompactContentGrant,
    compaction_grant: HistoryCompactionGrant,
}

fn scope() -> ContentGrantScope {
    ContentGrantScope::new(
        ExtensionId::parse(SOURCE).expect("valid synthetic source"),
        ContentKind::CodexUserText,
        FINGERPRINT,
    )
}

fn admitted_batch(
    event_id: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    observed_at_unix_ns: u64,
) -> ObservationBatch {
    ObservationBatch::new_deterministic(
        SOURCE,
        expected_cursor.map(str::to_owned),
        next_cursor,
        vec![StoredObservation {
            event_id: event_id.to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(SESSION.to_owned()),
                worker_id: Some("worker-d07".to_owned()),
                turn_id: Some(format!("turn-{event_id}")),
                operation_id: None,
            },
            observed_at_unix_ns,
            kind: ObservationKind::Message {
                role: "user".to_owned(),
            },
        }],
    )
    .expect("build deterministic v4 admission batch")
}

/// Creates a real v4 store with `cold_records` eligible messages and
/// `hot_records` newer messages, then archives the cold records with the D04
/// primitive. `compact=false` leaves its single cold row available for the
/// interrupted-phase child test.
fn create_fixture(tag: &str, cold_records: usize, hot_records: usize, compact: bool) -> V4Fixture {
    create_fixture_version(tag, cold_records, hot_records, compact, false)
}

fn create_fixture_v5(tag: &str, cold_records: usize, hot_records: usize) -> V4Fixture {
    create_fixture_version(tag, cold_records, hot_records, true, true)
}

fn create_fixture_version(
    tag: &str,
    cold_records: usize,
    hot_records: usize,
    compact: bool,
    v5: bool,
) -> V4Fixture {
    assert!(
        cold_records + hot_records <= 8,
        "synthetic D07 fixture is deliberately bounded"
    );
    let scratch = Scratch::new(tag);
    let database = scratch.db();
    let mut store = if v5 {
        CompactStore::create_fresh_v5(&database).expect("create real compact-v5 schema")
    } else {
        CompactStore::create_fresh_v4(&database).expect("create real compact-v4 schema")
    };

    let content_scope = scope();
    let active_grant = store
        .grant_evidence_content(&content_scope)
        .expect("grant exact synthetic private-content scope");
    let mut previous_cursor = None;
    for (index, observed_at) in (0..cold_records)
        .map(|_| 10_u64)
        .chain((0..hot_records).map(|_| 1_000_u64))
        .enumerate()
    {
        let cursor = format!("cursor-d07-{index}");
        let batch = admitted_batch(
            &format!("event-d07-{index}"),
            previous_cursor.as_deref(),
            &cursor,
            observed_at,
        );
        store.admit_batch(&batch).expect("admit v4 observation");
        previous_cursor = Some(cursor);
    }
    drop(store);

    let compaction_grant = read_compaction_grant(&database);
    if compact {
        let mut writer = open_compaction_connection(&database);
        let outcome =
            compact_one_batch_with_hook(&mut writer, &compaction_grant, 100, None, &[], |_| {})
                .expect("compact eligible v4 rows");
        assert_eq!(outcome.selected_records, cold_records);
        assert_eq!(outcome.archived_records, cold_records);
        assert_eq!(outcome.committed, cold_records != 0);
    }

    let mode_connection = Connection::open(&database).expect("check real-v4 fixture journal mode");
    let journal_mode: String = mode_connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("read real-v4 fixture journal mode");
    assert_eq!(
        journal_mode.to_ascii_lowercase(),
        "wal",
        "real compact-v4 fixture must preserve its required WAL mode"
    );

    V4Fixture {
        scratch,
        database,
        scope: content_scope,
        active_grant,
        compaction_grant,
    }
}

fn open_compaction_connection(database: &Path) -> Connection {
    let connection = Connection::open(database).expect("open second v4 compaction connection");
    connection
        .execute_batch("PRAGMA foreign_keys=ON;")
        .expect("enable v4 foreign-key enforcement on compactor connection");
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('read_incarnation', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [INCARNATION],
        )
        .expect("seed dormant compactor snapshot fence metadata");
    connection
}

fn read_compaction_grant(database: &Path) -> HistoryCompactionGrant {
    let connection = open_compaction_connection(database);
    let (epoch, nonce): (i64, Vec<u8>) = connection
        .query_row(
            "SELECT epoch, nonce FROM agenturm_content_grants
             WHERE source_id=?1 AND kind=?2 AND source_fingerprint=?3 AND enabled=1",
            params![SOURCE, KIND, FINGERPRINT.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read exact enabled content grant");
    HistoryCompactionGrant {
        source_id: SOURCE.to_owned(),
        session_id: Some(SESSION.to_owned()),
        target: ArchiveGrantTarget::from_content(ContentKind::CodexUserText)
            .expect("user text has an exact archive target"),
        source_fingerprint: FINGERPRINT,
        epoch,
        nonce: nonce.try_into().expect("grant nonce has exact length"),
    }
}

fn evidence_owner(grant: &HistoryCompactionGrant) -> EvidenceOwner {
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
    EvidenceOwner::new(
        grant.source_id.clone(),
        grant.session_id.clone(),
        access_domain,
    )
    .expect("valid synthetic evidence owner")
}

fn assert_no_staging_directories(parent: &Path) {
    let leftovers: Vec<_> = fs::read_dir(parent)
        .expect("read synthetic destination parent")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().starts_with(".agenturm-backup-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "backup/restore staging directories remain: {leftovers:?}"
    );
}

#[derive(Clone, Copy, Debug)]
enum Corruption {
    MissingBlock,
    WrongRecordDigest,
    WrongSlotOrdinal,
}

impl Corruption {
    fn all() -> [Self; 3] {
        [
            Self::MissingBlock,
            Self::WrongRecordDigest,
            Self::WrongSlotOrdinal,
        ]
    }
}

fn corrupt_archive(database: &Path, corruption: Corruption) {
    let connection = Connection::open(database).expect("open synthetic corruptible database");
    connection
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .expect("allow intentional test-only dangling block reference");
    let (block_id, ordinal): (i64, i64) = connection
        .query_row(
            "SELECT block_id, record_ordinal
             FROM agenturm_v4_observation_locators
             WHERE state='archive'
             ORDER BY event_id, revision
             LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read one archived locator for corruption");
    match corruption {
        Corruption::MissingBlock => {
            assert_eq!(
                connection
                    .execute(
                        "DELETE FROM agenturm_evidence_blocks WHERE block_id=?1",
                        [block_id],
                    )
                    .expect("delete referenced evidence block"),
                1
            );
        }
        Corruption::WrongRecordDigest => {
            connection
                .execute(
                    "UPDATE agenturm_v4_observation_locators
                     SET record_digest=zeroblob(32)
                     WHERE state='archive' AND block_id=?1 AND record_ordinal=?2",
                    params![block_id, ordinal],
                )
                .expect("replace locator's exact record digest");
        }
        Corruption::WrongSlotOrdinal => {
            connection
                .execute(
                    "UPDATE agenturm_v4_observation_locators
                     SET record_ordinal=127
                     WHERE state='archive' AND block_id=?1 AND record_ordinal=?2",
                    params![block_id, ordinal],
                )
                .expect("set an in-range but nonexistent block slot");
        }
    }
    drop(connection);
}

#[test]
fn v2_d07_corrupt() {
    for corruption in Corruption::all() {
        let fixture = create_fixture(&format!("corrupt-backup-{corruption:?}"), 2, 0, true);
        corrupt_archive(&fixture.database, corruption);
        let destination = fixture.scratch.0.join("rejected-backup");
        assert!(
            backup_api::backup(&fixture.database, &destination).is_err(),
            "{corruption:?} must fail compact-v4 integrity before backup publication"
        );
        assert!(!destination.exists(), "failed backup left a destination");
        assert_no_staging_directories(&fixture.scratch.0);
    }

    for corruption in Corruption::all() {
        let fixture = create_fixture(&format!("corrupt-restore-{corruption:?}"), 2, 0, true);
        let archive = fixture.scratch.0.join("valid-bundle");
        backup_api::backup(&fixture.database, &archive).expect("publish valid v4 bundle");
        corrupt_archive(&archive.join(HISTORY), corruption);

        let destination = fixture.scratch.0.join("rejected-restore");
        assert!(
            backup_api::restore(&archive, &destination).is_err(),
            "{corruption:?} must fail compact-v4 integrity before restore cutover"
        );
        assert!(
            !destination.exists(),
            "failed restore left a destination directory or file"
        );
        assert_no_staging_directories(&fixture.scratch.0);
    }
}

const LEASE_HOLDER_DB_ENV: &str = "AGENTURM_V2_D07_LEASE_DB";
const LEASE_HOLDER_BARRIER_ENV: &str = "AGENTURM_V2_D07_LEASE_BARRIER";

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn v2_d07_backup_takes_no_writer_lease_on_the_source() {
    // A backup source is only read. If backup opened it through the compact
    // writer path it would try to take the same writer lease a live
    // collector holds and fail with a lease conflict. A child process holds
    // the lease on the source for the whole backup, and backup must
    // succeed anyway.
    //
    // The holder has to be a separate process: the lease is an flock on an
    // open descriptor, so a second acquire in the same process succeeds and
    // would prove nothing.
    if std::env::var_os(LEASE_HOLDER_DB_ENV).is_some() {
        v2_d07_lease_holder_child();
        return;
    }

    let fixture = create_fixture("no-writer-lease", 2, 1, true);
    let source_dir = fixture.scratch.0.clone();
    let barrier = PauseBarrier::new();
    let mut holder = LeaseHolder::spawn(&fixture.database, &barrier.address());
    let (mut release, report) = barrier.accept_phase(&mut holder.child);
    assert_eq!(
        report, "holding",
        "lease holder must report it holds the lease"
    );

    // The lease is held by the child, so this process must be refused a
    // writer open on the same source.
    assert!(
        CompactStore::open_existing(&fixture.database).is_err(),
        "the child must hold the writer lease across processes"
    );

    let destination = source_dir.parent().expect("parent of source").join(format!(
        "agenturm-v2-d07-no-lease-backup-{}-{}",
        std::process::id(),
        UNIQUE.fetch_add(1, Ordering::Relaxed)
    ));
    backup_api::backup(&fixture.database, &destination)
        .expect("backup must not need the writer lease held by another process");

    // Tell the holder to exit and release the lease, then wait for a clean
    // exit rather than killing it, so the lease is released the normal way.
    std::io::Write::write_all(&mut release, b"done\n").expect("tell the lease holder to exit");
    let status = holder.child.wait_for_exit();
    assert!(
        status.success(),
        "lease holder must exit cleanly after backup: {status:?}"
    );
    fs::remove_dir_all(&destination).expect("clean up published backup");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v2_d07_lease_holder_child() {
    let database = PathBuf::from(std::env::var_os(LEASE_HOLDER_DB_ENV).expect("lease database"));
    let address = std::env::var(LEASE_HOLDER_BARRIER_ENV).expect("lease barrier");
    let _lease = CompactStore::open_existing(&database).expect("child takes the writer lease");
    let mut stream = TcpStream::connect(address).expect("connect D07 lease barrier");
    std::io::Write::write_all(&mut stream, b"holding\n").expect("report the lease is held");
    // Wait for the parent to finish its backup, then exit and release.
    let mut line = String::new();
    let _ = BufReader::new(stream).read_line(&mut line);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct LeaseHolder {
    child: PauseChild,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl LeaseHolder {
    fn spawn(database: &Path, barrier: &str) -> Self {
        let child = Command::new(std::env::current_exe().expect("locate D07 test executable"))
            .args([
                "--exact",
                "v2_d07_backup_takes_no_writer_lease_on_the_source",
                "--nocapture",
            ])
            .env(LEASE_HOLDER_DB_ENV, database)
            .env(LEASE_HOLDER_BARRIER_ENV, barrier)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn D07 lease holder child");
        Self {
            child: PauseChild {
                child,
                reaped: false,
            },
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl PauseChild {
    fn wait_for_exit(&mut self) -> std::process::ExitStatus {
        let status = self.child.wait().expect("reap D07 lease holder child");
        self.reaped = true;
        status
    }
}

#[test]
fn v2_d07_backup_rejects_invalid_grant_source_before_publication() {
    // A grant table can hold a source ID that is not a valid extension ID.
    // Backup must refuse it before publishing anything: a grant that cannot
    // be named cannot be revoked, and would otherwise survive into the
    // restored copy as an active approval.
    //
    // This asserts the outcome only. Backup also checks the ID's byte length
    // in SQLite before loading it, so an oversized value is never read into
    // memory in full, but a test cannot observe that from the result: an
    // unbounded scan reaches the same refusal by parsing and rejecting the
    // value after loading it.
    for (label, source_id) in [
        ("empty", String::new()),
        ("97 bytes", "x".repeat(97)),
        ("very large", "x".repeat(1 << 20)),
        ("leading uppercase", "Fixture.source".to_owned()),
        ("embedded space", "fixture source".to_owned()),
    ] {
        let fixture = create_fixture(&format!("invalid-grant-source-{label}"), 2, 0, true);
        let connection = Connection::open(&fixture.database).expect("open synthetic store");
        let changed = connection
            .execute(
                "UPDATE agenturm_content_grants SET source_id = ?1 WHERE enabled = 1",
                params![source_id],
            )
            .expect("plant an invalid enabled grant source");
        assert!(changed > 0, "fixture must hold an enabled grant to corrupt");
        drop(connection);

        let destination = fixture.scratch.0.join("rejected-invalid-grant");
        match backup_api::backup(&fixture.database, &destination) {
            Err(error) => assert!(
                error.contains("invalid grant source"),
                "unexpected error for the {label} grant source: {error}"
            ),
            Ok(()) => panic!("backup succeeded for the {label} grant source; it must fail"),
        }
        assert!(
            !destination.exists(),
            "failed backup for {label} left a destination"
        );
        assert_no_staging_directories(&fixture.scratch.0);
    }
}

#[test]
fn v2_d07_backup_accepts_valid_unusual_grant_source() {
    // Control for the test above: '.', '-', '_' and '/' are allowed in an
    // extension ID, so a source using them is a valid grant that backup
    // must revoke and publish normally.
    let fixture = create_fixture("valid-grant-source", 2, 0, true);
    let connection = Connection::open(&fixture.database).expect("open synthetic store");
    let changed = connection
        .execute(
            "UPDATE agenturm_content_grants SET source_id = ?1 WHERE enabled = 1",
            params!["fixture.valid-source_1/with.dots"],
        )
        .expect("plant a valid unusual grant source");
    assert!(changed > 0, "fixture must hold an enabled grant");
    drop(connection);

    let destination = fixture.scratch.0.join("accepted-valid-grant");
    backup_api::backup(&fixture.database, &destination)
        .expect("a valid unusual grant source must not block backup");
    let restored = destination.join(HISTORY);
    let restored_connection = Connection::open_with_flags(
        &restored,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .expect("open published backup");
    let enabled: i64 = restored_connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_content_grants WHERE enabled = 1",
            [],
            |row| row.get(0),
        )
        .expect("count enabled grants in the published backup");
    assert_eq!(
        enabled, 0,
        "published backup must not contain an enabled grant"
    );
}

#[test]
fn v2_d07_access() {
    let fixture = create_fixture("access", 1, 1, true);
    let archive = fixture.scratch.0.join("bundle");
    let restored_directory = fixture.scratch.0.join("restored");
    backup_api::backup(&fixture.database, &archive).expect("back up compact-v4 history");
    backup_api::restore(&archive, &restored_directory).expect("restore compact-v4 history");

    let restored_path = restored_directory.join(HISTORY);
    let mut restored =
        CompactStore::open_existing(&restored_path).expect("open restored compact-v4 store");
    restored
        .check_integrity()
        .expect("restored compact-v4 store passes integrity");
    let owner = evidence_owner(&fixture.compaction_grant);
    let authorized_sessions = BTreeSet::from([SESSION.to_owned()]);

    assert!(
        restored
            .read_evidence_blocks(
                &fixture.scope,
                &fixture.active_grant,
                &owner,
                &authorized_sessions,
                8,
                None,
            )
            .is_err(),
        "the pre-backup grant must not authorize restored private evidence"
    );

    let fresh_grant = restored
        .grant_evidence_content(&fixture.scope)
        .expect("reauthorize the exact restored scope");
    let expected_cursor = restored
        .source_cursor(SOURCE)
        .expect("read restored source cursor")
        .expect("fixture admitted a source cursor");
    let next = admitted_batch(
        "event-after-restore",
        Some(&expected_cursor),
        "cursor-after-restore",
        10,
    );
    restored
        .admit_batch(&next)
        .expect("admit private evidence after reauthorization");

    // The old archived block remains bound to its old approval domain. Prove
    // the fresh grant can authorize a subsequent exact archive, without
    // claiming that reauthorization discloses old-domain blocks.
    let fresh_compaction_grant = read_compaction_grant(&restored_path);
    let mut compactor = open_compaction_connection(&restored_path);
    let outcome = compact_one_batch_with_hook(
        &mut compactor,
        &fresh_compaction_grant,
        100,
        None,
        &[],
        |_| {},
    )
    .expect("compact newly admitted evidence under fresh authorization");
    assert_eq!(outcome.archived_records, 1);
    drop(compactor);
    let fresh_owner = evidence_owner(&fresh_compaction_grant);
    let blocks = restored
        .read_evidence_blocks(
            &fixture.scope,
            &fresh_grant,
            &fresh_owner,
            &authorized_sessions,
            8,
            None,
        )
        .expect("fresh authorization permits the newly archived evidence read");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].record_count, 1);
    assert_no_staging_directories(&fixture.scratch.0);
}

#[test]
fn v2_d07_mixed() {
    let fixture = create_fixture("mixed", 2, 1, true);
    let archive = fixture.scratch.0.join("bundle");
    let restored_directory = fixture.scratch.0.join("restored");
    backup_api::backup(&fixture.database, &archive).expect("back up mixed v4 history");
    backup_api::restore(&archive, &restored_directory).expect("restore mixed v4 history");
    let restored_path = restored_directory.join(HISTORY);

    let source_store =
        CompactStore::open_existing(&fixture.database).expect("reopen source compact-v4 store");
    let restored_store =
        CompactStore::open_existing(&restored_path).expect("open restored compact-v4 store");
    source_store
        .check_integrity()
        .expect("source compact-v4 integrity");
    restored_store
        .check_integrity()
        .expect("restored compact-v4 integrity");
    assert_eq!(
        source_store.source_cursor(SOURCE).expect("source cursor"),
        restored_store
            .source_cursor(SOURCE)
            .expect("restored cursor")
    );
    drop(source_store);
    drop(restored_store);

    let source = Connection::open_with_flags(
        &fixture.database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .expect("open source rows read-only");
    let restored = Connection::open_with_flags(
        &restored_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .expect("open restored rows read-only");
    for (table, order) in [
        ("agenturm_observations", "source_key, event_id, revision"),
        (
            "agenturm_v4_observation_locators",
            "source_key, event_id, revision",
        ),
        ("agenturm_v4_locator_manifest", "source_key"),
        ("agenturm_evidence_blocks", "block_id"),
        ("agenturm_ingest_receipts", "request_id"),
        ("agenturm_history_batches", "sequence"),
        ("agenturm_source_state", "source_id"),
        ("agenturm_content_cursor_proofs", "request_id"),
    ] {
        assert_eq!(
            table_rows(&source, table, order),
            table_rows(&restored, table, order),
            "restored {table} rows must match source row by row"
        );
    }
    assert_eq!(tier_counts(&source), (1, 2, 1));
    assert_eq!(tier_counts(&restored), (1, 2, 1));
    assert_no_staging_directories(&fixture.scratch.0);
}

fn table_rows(connection: &Connection, table: &str, order: &str) -> Vec<Vec<Value>> {
    let sql = format!("SELECT * FROM {table} ORDER BY {order} LIMIT 32");
    let mut statement = connection
        .prepare(&sql)
        .expect("prepare bounded synthetic row comparison");
    let column_count = statement.column_count();
    statement
        .query_map([], |row| {
            (0..column_count)
                .map(|column| row.get::<_, Value>(column))
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("query bounded synthetic table rows")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("read bounded synthetic table rows")
}

fn tier_counts(connection: &Connection) -> (i64, i64, i64) {
    connection
        .query_row(
            "SELECT
                 (SELECT COUNT(*) FROM agenturm_observations),
                 (SELECT COUNT(*) FROM agenturm_v4_observation_locators WHERE state='archive'),
                 (SELECT COUNT(*) FROM agenturm_evidence_blocks)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("count compact-v4 hot, archived and evidence rows")
}

#[test]
fn v2_d07_interrupted() {
    let points = [
        ("selection", FaultPoint::AfterSelection),
        ("encoding", FaultPoint::AfterEncoding),
        ("block-insert", FaultPoint::AfterBlockInsert),
        ("locator-update", FaultPoint::AfterLocatorUpdate),
        ("hot-delete", FaultPoint::AfterHotDelete),
        ("postcommit", FaultPoint::AfterCommit),
    ];

    if let Ok(child_phase) = std::env::var(CHILD_PHASE_ENV) {
        let point = points
            .iter()
            .find_map(|(name, point)| (*name == child_phase).then_some(*point))
            .expect("known D07 compaction pause phase");
        let database =
            PathBuf::from(std::env::var_os(CHILD_DB_ENV).expect("D07 child database path"));
        let barrier = std::env::var(CHILD_BARRIER_ENV).expect("D07 child barrier address");
        let mut writer = open_compaction_connection(&database);
        let _pause = test_faults::pause_at(point, barrier);
        let result = compact_one_batch_with_hook(
            &mut writer,
            &read_compaction_grant(&database),
            100,
            None,
            &[],
            |_| {},
        );
        panic!("D07 child passed its {child_phase} pause checkpoint: {result:?}");
    }

    for (phase, _) in points {
        let fixture = create_fixture(&format!("interrupted-{phase}"), 1, 0, false);
        let barrier = PauseBarrier::new();
        let mut child = PauseChild::spawn(phase, &fixture.database, &barrier.address());
        let (stream, observed_phase) = barrier.accept_phase(&mut child);
        assert_eq!(observed_phase, phase, "child reached requested phase");

        let archive = fixture.scratch.0.join("paused-bundle");
        backup_api::backup(&fixture.database, &archive)
            .expect("take compact-v4 backup while compaction is paused");
        assert_atomic_tier_snapshot(&archive.join(HISTORY), phase, phase == "postcommit");
        assert_no_staging_directories(&fixture.scratch.0);

        let status = child.kill_and_wait();
        drop(stream);
        assert_child_terminated(phase, &status);

        let reopened =
            CompactStore::open_existing(&fixture.database).expect("reopen after paused compaction");
        reopened
            .check_integrity()
            .expect("one canonical hot-or-archived row after reopen");
        drop(reopened);
        let connection = Connection::open_with_flags(
            &fixture.database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .expect("read reopened compact-v4 row counts");
        assert_eq!(
            visible_copy_count(&connection, "event-d07-0"),
            1,
            "{phase} leaves one canonical event after reopen"
        );
        assert_atomic_tier_snapshot(&fixture.database, phase, phase == "postcommit");
    }
}

fn assert_atomic_tier_snapshot(database: &Path, phase: &str, should_be_archived: bool) {
    let connection = Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .expect("open atomic v4 snapshot read-only");
    let counts = tier_counts(&connection);
    let expected = if should_be_archived {
        (0, 1, 1)
    } else {
        (1, 0, 0)
    };
    assert_eq!(
        counts, expected,
        "{phase} snapshot/reopen must show its complete committed tier state"
    );
    assert_eq!(
        visible_copy_count(&connection, "event-d07-0"),
        1,
        "{phase} snapshot contains exactly one canonical event copy"
    );
}

fn visible_copy_count(connection: &Connection, event_id: &str) -> i64 {
    connection
        .query_row(
            "SELECT
                 (SELECT COUNT(*) FROM agenturm_observations
                  WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=0)
               + (SELECT COUNT(*) FROM agenturm_v4_observation_locators
                  WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=0
                    AND state='archive')",
            [event_id],
            |row| row.get(0),
        )
        .expect("count exact hot-or-archived event revision")
}

struct PauseBarrier {
    listener: TcpListener,
}

impl PauseBarrier {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind D07 pause barrier");
        listener
            .set_nonblocking(true)
            .expect("make D07 pause barrier nonblocking");
        Self { listener }
    }

    fn address(&self) -> String {
        self.listener
            .local_addr()
            .expect("read D07 pause barrier address")
            .to_string()
    }

    fn accept_phase(&self, child: &mut PauseChild) -> (TcpStream, String) {
        let deadline = Instant::now() + CHILD_TIMEOUT;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_read_timeout(Some(CHILD_TIMEOUT))
                        .expect("set D07 phase read timeout");
                    let mut line = String::new();
                    BufReader::new(&stream)
                        .read_line(&mut line)
                        .expect("read D07 child pause phase");
                    return (stream, line.trim().to_owned());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Some(status) = child.child.try_wait().expect("check D07 child") {
                        child.reaped = true;
                        panic!("D07 child exited before pause checkpoint: {status}");
                    }
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for D07 child pause checkpoint"
                    );
                    std::thread::yield_now();
                }
                Err(error) => panic!("accept D07 child pause checkpoint: {error}"),
            }
        }
    }
}

struct PauseChild {
    child: Child,
    reaped: bool,
}

impl PauseChild {
    fn spawn(phase: &str, database: &Path, barrier: &str) -> Self {
        let child = Command::new(std::env::current_exe().expect("locate D07 test executable"))
            .args(["--exact", "v2_d07_interrupted", "--nocapture"])
            .env(CHILD_PHASE_ENV, phase)
            .env(CHILD_DB_ENV, database)
            .env(CHILD_BARRIER_ENV, barrier)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn D07 paused compaction child");
        Self {
            child,
            reaped: false,
        }
    }

    fn kill_and_wait(&mut self) -> std::process::ExitStatus {
        let _ = self.child.kill();
        let status = self.child.wait().expect("reap D07 paused child");
        self.reaped = true;
        status
    }
}

impl Drop for PauseChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(unix)]
fn assert_child_terminated(phase: &str, status: &std::process::ExitStatus) {
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(
        status.signal(),
        Some(9),
        "D07 paused child must be terminated with SIGKILL at {phase}, got {status:?}"
    );
}

#[cfg(not(unix))]
fn assert_child_terminated(phase: &str, status: &std::process::ExitStatus) {
    assert!(
        !status.success(),
        "D07 paused child must be terminated at {phase}, got {status}"
    );
}

fn observation_summary(page: &ObservationPage) -> Vec<(&str, u32, u64)> {
    page.observations
        .iter()
        .map(|row| (row.event_id.as_str(), row.revision, row.observed_at_unix_ns))
        .collect()
}

fn authorized_sessions() -> BTreeSet<String> {
    BTreeSet::from([SESSION.to_owned()])
}

#[test]
fn v2_d07_grant_scoped_archived_read_parity_and_pagination() {
    let fixture = create_fixture("grant-read-parity", 2, 1, true);
    let store = CompactStore::open_existing(&fixture.database).expect("reopen compact-v4 fixture");
    let sessions = authorized_sessions();
    let query = ObservationQuery::latest(10);

    let bare = store
        .query_observations(&query)
        .expect("bare compact history stays hot-only");
    assert_eq!(
        observation_summary(&bare),
        [("event-d07-2", 0, 1_000)],
        "bare history must not expose archived rows"
    );

    let granted = store
        .query_observations_with_grant(&query, &fixture.scope, &fixture.active_grant, &sessions)
        .expect("grant-scoped compact history routes archived and hot rows");
    assert_eq!(
        observation_summary(&granted),
        [
            ("event-d07-0", 0, 10),
            ("event-d07-1", 0, 10),
            ("event-d07-2", 0, 1_000),
        ],
        "archived and hot rows must retain oldest-to-newest durable order"
    );
    assert!(!granted.has_more);

    let newest = store
        .query_observations_with_grant(
            &ObservationQuery::latest(2),
            &fixture.scope,
            &fixture.active_grant,
            &sessions,
        )
        .expect("query granted newest page");
    assert_eq!(
        observation_summary(&newest),
        [("event-d07-1", 0, 10), ("event-d07-2", 0, 1_000)]
    );
    assert!(newest.has_more);
    assert!(newest.older_position().is_some());
    let mut older_query = ObservationQuery::latest(2);
    older_query.harness_id = Some(SOURCE.to_owned());
    older_query.session_id = Some(SESSION.to_owned());
    older_query.snapshot_id = Some(newest.snapshot_id);
    older_query.before = newest.older_position();
    let older = store
        .query_observations_with_grant(
            &older_query,
            &fixture.scope,
            &fixture.active_grant,
            &sessions,
        )
        .expect("continue grant-scoped page into archived history");
    assert_eq!(observation_summary(&older), [("event-d07-0", 0, 10)]);
    assert!(!older.has_more);
}

#[test]
fn v2_d07_grant_scoped_filtered_history_routes_archived_rows() {
    let fixture = create_fixture("grant-filtered-routes", 2, 1, true);
    let store = CompactStore::open_existing(&fixture.database).expect("reopen compact-v4 fixture");
    let sessions = authorized_sessions();
    let allowed = BTreeSet::from([ExtensionId::parse(SOURCE).expect("valid source")]);
    let empty_allowed = BTreeSet::new();
    let mut scoped_query = ObservationQuery::latest(10);
    scoped_query.harness_id = Some(SOURCE.to_owned());
    scoped_query.session_id = Some(SESSION.to_owned());

    let granted_sources = store
        .query_observations_from_sources_with_grant(
            &scoped_query,
            &allowed,
            &fixture.scope,
            &fixture.active_grant,
            &sessions,
        )
        .expect("grant-scoped source-filtered history");
    assert_eq!(
        observation_summary(&granted_sources),
        [
            ("event-d07-0", 0, 10),
            ("event-d07-1", 0, 10),
            ("event-d07-2", 0, 1_000),
        ]
    );
    let bare_sources = store
        .query_observations_from_sources(&scoped_query, &allowed)
        .expect("bare source-filtered history remains hot-only");
    assert_eq!(
        observation_summary(&bare_sources),
        [("event-d07-2", 0, 1_000)]
    );
    let denied_sources = store
        .query_observations_from_sources_with_grant(
            &scoped_query,
            &empty_allowed,
            &fixture.scope,
            &fixture.active_grant,
            &sessions,
        )
        .expect("empty allowed-source set returns no rows");
    assert!(denied_sources.observations.is_empty());

    let turn = store
        .query_turn_observations_with_grant(
            &scoped_query,
            "turn-event-d07-0",
            &fixture.scope,
            &fixture.active_grant,
            &sessions,
        )
        .expect("grant-scoped turn history routes archived rows");
    assert_eq!(observation_summary(&turn), [("event-d07-0", 0, 10)]);
    assert!(
        store
            .query_turn_observations(&scoped_query, "turn-event-d07-0")
            .expect("bare turn history remains hot-only")
            .observations
            .is_empty()
    );

    let worker_turn = store
        .query_worker_turn_observations_with_grant(
            &scoped_query,
            "turn-event-d07-0",
            Some("worker-d07"),
            &fixture.scope,
            &fixture.active_grant,
            &sessions,
        )
        .expect("grant-scoped worker-turn history routes archived rows");
    assert_eq!(observation_summary(&worker_turn), [("event-d07-0", 0, 10)]);
    assert!(
        store
            .query_worker_turn_observations_with_grant(
                &scoped_query,
                "turn-event-d07-0",
                Some("worker-other"),
                &fixture.scope,
                &fixture.active_grant,
                &sessions,
            )
            .expect("wrong worker filter returns no rows")
            .observations
            .is_empty()
    );
    assert!(
        store
            .query_worker_turn_observations(&scoped_query, "turn-event-d07-0", Some("worker-d07"))
            .expect("bare worker-turn history remains hot-only")
            .observations
            .is_empty()
    );

    let worker = store
        .query_worker_observations_with_grant(
            &scoped_query,
            Some("worker-d07"),
            &fixture.scope,
            &fixture.active_grant,
            &sessions,
        )
        .expect("grant-scoped worker history routes archived rows");
    assert_eq!(
        observation_summary(&worker),
        [
            ("event-d07-0", 0, 10),
            ("event-d07-1", 0, 10),
            ("event-d07-2", 0, 1_000),
        ]
    );
    let bare_worker = store
        .query_worker_observations(&scoped_query, Some("worker-d07"))
        .expect("bare worker history remains hot-only");
    assert_eq!(
        observation_summary(&bare_worker),
        [("event-d07-2", 0, 1_000)]
    );
    assert!(
        store
            .query_worker_observations_with_grant(
                &scoped_query,
                None,
                &fixture.scope,
                &fixture.active_grant,
                &sessions,
            )
            .expect("workerless filter returns no rows")
            .observations
            .is_empty()
    );

    assert!(matches!(
        store.query_host_history_with_grant(
            &scoped_query,
            None,
            &fixture.scope,
            &fixture.active_grant,
            &sessions,
        ),
        Err(StoreError::Invalid(_))
    ));
    assert!(
        store
            .query_host_history_with_grant(
                &ObservationQuery::latest(5),
                None,
                &fixture.scope,
                &fixture.active_grant,
                &sessions,
            )
            .expect("grant-scoped host history preserves host-only filter")
            .observations
            .is_empty()
    );
}

#[test]
fn v2_d07_grant_scoped_v5_archived_read_parity() {
    let fixture = create_fixture_v5("grant-read-v5", 2, 1);
    let store = CompactStore::open_existing(&fixture.database).expect("reopen compact-v5 fixture");
    let sessions = authorized_sessions();
    let query = ObservationQuery::latest(10);
    let bare = store
        .query_observations(&query)
        .expect("bare compact-v5 history remains hot-only");
    assert_eq!(observation_summary(&bare), [("event-d07-2", 0, 1_000)]);
    let granted = store
        .query_observations_with_grant(&query, &fixture.scope, &fixture.active_grant, &sessions)
        .expect("grant-scoped compact-v5 history routes archived rows");
    assert_eq!(
        observation_summary(&granted),
        [
            ("event-d07-0", 0, 10),
            ("event-d07-1", 0, 10),
            ("event-d07-2", 0, 1_000),
        ]
    );
}

#[test]
fn v2_d07_grant_scoped_archived_read_fails_closed_on_denied_scope() {
    let fixture = create_fixture("grant-denied-scope", 1, 1, true);
    let mut store =
        CompactStore::open_existing(&fixture.database).expect("reopen compact-v4 fixture");
    let query = ObservationQuery::latest(10);

    assert!(
        store
            .query_observations_with_grant(
                &query,
                &fixture.scope,
                &fixture.active_grant,
                &BTreeSet::new(),
            )
            .expect("no authorized session returns no rows")
            .observations
            .is_empty()
    );
    assert!(
        store
            .query_observations_with_grant(
                &query,
                &fixture.scope,
                &fixture.active_grant,
                &BTreeSet::from(["other-session".to_owned()]),
            )
            .expect("wrong authorized session returns no rows")
            .observations
            .is_empty()
    );

    for (label, scope) in [
        (
            "wrong source",
            ContentGrantScope::new(
                ExtensionId::parse("other.d07").expect("valid other source"),
                ContentKind::CodexUserText,
                FINGERPRINT,
            ),
        ),
        (
            "wrong fingerprint",
            ContentGrantScope::new(
                ExtensionId::parse(SOURCE).expect("valid source"),
                ContentKind::CodexUserText,
                [0x58; 32],
            ),
        ),
        (
            "wrong kind",
            ContentGrantScope::new(
                ExtensionId::parse(SOURCE).expect("valid source"),
                ContentKind::PiUserText,
                FINGERPRINT,
            ),
        ),
    ] {
        assert!(
            matches!(
                store.query_observations_with_grant(
                    &query,
                    &scope,
                    &fixture.active_grant,
                    &authorized_sessions(),
                ),
                Err(StoreError::StaleContentGrant)
            ),
            "mismatched grant scope must fail closed for {label}"
        );
    }
    assert!(
        store
            .revoke_evidence_content(&fixture.scope)
            .expect("revoke synthetic grant")
    );
    assert!(matches!(
        store.query_observations_with_grant(
            &query,
            &fixture.scope,
            &fixture.active_grant,
            &authorized_sessions(),
        ),
        Err(StoreError::StaleContentGrant)
    ));
}

#[test]
fn v2_d07_grant_scoped_archived_read_rejects_corrupt_or_missing_evidence() {
    for corruption in Corruption::all() {
        let fixture = create_fixture(
            &format!("grant-evidence-corruption-{corruption:?}"),
            1,
            0,
            true,
        );
        corrupt_archive(&fixture.database, corruption);
        let store =
            CompactStore::open_existing(&fixture.database).expect("reopen corruptible fixture");
        let result = store.query_observations_with_grant(
            &ObservationQuery::latest(10),
            &fixture.scope,
            &fixture.active_grant,
            &authorized_sessions(),
        );
        assert!(
            matches!(result, Err(StoreError::CompactStore(_))),
            "corrupt or missing archived evidence must fail closed for {corruption:?}, got {result:?}"
        );
    }
}

#[test]
fn v2_d07_grant_scoped_read_preserves_replay_conflict_and_correction_semantics() {
    let fixture = create_fixture("grant-replay-correction", 1, 1, true);
    let mut store =
        CompactStore::open_existing(&fixture.database).expect("reopen compact-v4 fixture");
    let query = ObservationQuery::latest(10);

    let replay = admitted_batch("event-d07-0", Some("cursor-d07-1"), "cursor-d07-replay", 10);
    assert!(matches!(
        store.admit_batch(&replay).expect("replay archived event"),
        AdmissionOutcome::Committed { inserted: 0, .. }
    ));
    let after_replay = store
        .query_observations_with_grant(
            &query,
            &fixture.scope,
            &fixture.active_grant,
            &authorized_sessions(),
        )
        .expect("replayed archived event remains visible once");
    assert_eq!(
        observation_summary(&after_replay),
        [("event-d07-0", 0, 10), ("event-d07-1", 0, 1_000)]
    );

    let conflict = ObservationBatch::new_deterministic(
        SOURCE,
        Some("cursor-d07-replay".to_owned()),
        "cursor-d07-conflict",
        vec![StoredObservation {
            event_id: "event-d07-0".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(SESSION.to_owned()),
                worker_id: Some("worker-d07".to_owned()),
                turn_id: Some("turn-event-d07-0".to_owned()),
                operation_id: None,
            },
            observed_at_unix_ns: 10,
            kind: ObservationKind::Message {
                role: "assistant".to_owned(),
            },
        }],
    )
    .expect("build conflicting archived event batch");
    match store.admit_batch(&conflict) {
        Err(StoreError::EventConflict { event_id }) => assert_eq!(event_id, "event-d07-0"),
        other => panic!("archived replay conflict must remain fail-closed, got {other:?}"),
    }

    let correction = ObservationBatch::new_deterministic(
        SOURCE,
        Some("cursor-d07-replay".to_owned()),
        "cursor-d07-correction",
        vec![StoredObservation {
            event_id: "event-d07-0".to_owned(),
            revision: 1,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(SESSION.to_owned()),
                worker_id: Some("worker-d07".to_owned()),
                turn_id: Some("turn-event-d07-0".to_owned()),
                operation_id: None,
            },
            observed_at_unix_ns: 15,
            kind: ObservationKind::Message {
                role: "assistant".to_owned(),
            },
        }],
    )
    .expect("build correction for archived event");
    assert!(matches!(
        store
            .admit_batch(&correction)
            .expect("admit correction for archived event"),
        AdmissionOutcome::Committed { inserted: 1, .. }
    ));

    let with_revisions = store
        .query_observations_with_grant(
            &query,
            &fixture.scope,
            &fixture.active_grant,
            &authorized_sessions(),
        )
        .expect("grant-scoped read exposes archived and corrected revisions");
    assert_eq!(
        observation_summary(&with_revisions),
        [
            ("event-d07-0", 0, 10),
            ("event-d07-0", 1, 15),
            ("event-d07-1", 0, 1_000),
        ]
    );
    let bare = store
        .query_observations(&query)
        .expect("bare read remains hot-only after correction");
    assert_eq!(
        observation_summary(&bare),
        [("event-d07-0", 1, 15), ("event-d07-1", 0, 1_000)]
    );
}

#[test]
fn v2_d07_legacy() {
    let scratch = Scratch::new("legacy");
    let database = scratch.db();
    let mut store = Store::open_collector(&database).expect("create existing legacy history");
    let batch = ObservationBatch::new_deterministic(
        "harness.legacy",
        None,
        "legacy-cursor",
        vec![StoredObservation {
            event_id: "legacy-event".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("legacy-session".to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 7,
            kind: ObservationKind::SessionStarted,
        }],
    )
    .expect("build legacy history batch");
    store
        .commit_batch(&batch)
        .expect("admit legacy observation");
    let expected_observations = store.observations().expect("read legacy source rows");
    let archive = scratch.0.join("legacy-bundle");
    Store::backup_workspace_bundle(&database, &archive)
        .expect("existing legacy bundle backup remains supported");
    let restored_directory = scratch.0.join("legacy-restored");
    Store::restore_workspace_bundle(&archive, &restored_directory)
        .expect("existing legacy bundle restore remains supported");
    let restored_path = restored_directory.join(HISTORY);
    let restored = Store::open_read_only(&restored_path).expect("open restored legacy history");
    restored
        .check_history_integrity()
        .expect("restored legacy history passes its existing integrity check");
    assert_eq!(
        restored.observations().expect("read restored legacy rows"),
        expected_observations
    );
    assert_eq!(
        restored
            .source_cursor("harness.legacy")
            .expect("read restored legacy cursor")
            .as_deref(),
        Some("legacy-cursor")
    );
    assert_no_staging_directories(&scratch.0);
}
