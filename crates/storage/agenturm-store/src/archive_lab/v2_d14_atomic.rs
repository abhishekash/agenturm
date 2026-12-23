//! D14 atomicity tests for D04 compaction, supported reclamation and cutover.

use super::*;
use crate::history_compactor::{
    ArchiveGrantTarget, FaultPoint as D04FaultPoint, HistoryCompactionGrant,
};
use crate::physical_compaction::CompactionStatus;
use d14_reclaim_faults::{
    FaultPoint as ReclaimFaultPoint, install as install_reclaim_fault, set_space_override,
};
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const D04_CHILD_POINT_ENV: &str = "AGENTURM_D14_D04_CRASH_POINT";
const D04_CHILD_DB_ENV: &str = "AGENTURM_D14_D04_CRASH_DB";
const D04_CHILD_BARRIER_ENV: &str = "AGENTURM_D14_D04_CRASH_BARRIER";
const PHYSICAL_CHILD_DB_ENV: &str = "AGENTURM_D14_PHYSICAL_CRASH_DB";
const ATOMIC_SOURCE: &str = "fixture.storage-a";
const ATOMIC_SESSION: &str = "session-atomic";
const ATOMIC_GRANT_FINGERPRINT: [u8; 32] = [0x44; 32];
const RECLAMATION_FILLER_KEY: &str = "v2_d14_reclamation_filler";
const RECLAMATION_FILLER_BYTES: usize = 16 * 1024 * 1024;
static NEXT_ATOMIC_SCRATCH: AtomicU64 = AtomicU64::new(0);

struct AtomicScratch {
    root: PathBuf,
}

impl AtomicScratch {
    fn new(label: &str) -> Self {
        let sequence = NEXT_ATOMIC_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!(
            "agenturm-d14-atomic-{label}-{}-{sequence}",
            std::process::id()
        ));
        create_private_dir(&root).expect("create private atomic scratch");
        Self { root }
    }
}

impl Drop for AtomicScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn insert_read_incarnation(archive: &CompactStore) -> Result<(), String> {
    archive
        .diagnostic_connection()
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('read_incarnation', '0123456789abcdef0123456789abcdef')",
            [],
        )
        .map_err(|error| format!("insert read incarnation: {error}"))?;
    Ok(())
}

fn atomic_usage_batch(
    session: &str,
    count: usize,
    cursor_suffix: &str,
) -> Result<ObservationBatch, String> {
    let mut observations = Vec::with_capacity(count);
    for index in 0..count {
        observations.push(StoredObservation {
            event_id: format!("d14-atomic-event-{index:04}"),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(session.to_owned()),
                worker_id: None,
                turn_id: Some("turn-atomic".to_owned()),
                operation_id: Some("operation-atomic".to_owned()),
            },
            observed_at_unix_ns: BASE_TIME_NS + D14_SEED + 31 + index as u64,
            kind: ObservationKind::Usage {
                input_tokens: Some(11 + index as u64),
                output_tokens: Some(5),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(16 + index as u64),
            },
        });
    }
    ObservationBatch::new_deterministic(
        ATOMIC_SOURCE,
        None,
        format!("d14-atomic-cursor-{cursor_suffix}"),
        observations,
    )
    .map_err(|error| format!("construct atomic usage batch: {error}"))
}

fn create_atomic_archive(
    scratch: &AtomicScratch,
    label: &str,
    observation_count: usize,
    compact: bool,
    filler_bytes: usize,
) -> Result<PathBuf, String> {
    let archive_dir = scratch.root.join(label);
    create_private_dir(&archive_dir)?;
    let database = archive_dir.join("history.sqlite");
    let mut archive = CompactStore::create_fresh_v5(&database)
        .map_err(|error| format!("create V5 archive {label}: {error:?}"))?;
    insert_read_incarnation(&archive)?;
    let scope = MetadataGrantScope::new(
        ExtensionId::parse(ATOMIC_SOURCE).map_err(|error| format!("source: {error}"))?,
        MetadataGrantKind::Usage,
        ATOMIC_GRANT_FINGERPRINT,
    );
    let grant = archive
        .grant_evidence_metadata(&scope)
        .map_err(|error| format!("grant usage authority: {error:?}"))?;
    let batch = atomic_usage_batch(ATOMIC_SESSION, observation_count, label)?;
    match archive
        .admit_batch(&batch)
        .map_err(|error| format!("admit atomic usage batch: {error:?}"))?
    {
        AdmissionOutcome::Committed { inserted, .. } if inserted == observation_count => {}
        other => {
            return Err(format!(
                "atomic admission did not commit expected rows: {other:?}"
            ));
        }
    }
    if compact {
        let authority = d08::metadata_grant_authority(
            archive.diagnostic_connection(),
            &grant,
            Some(ATOMIC_SESSION.to_owned()),
        )
        .map_err(|error| format!("derive atomic usage authority: {error:?}"))?;
        let mut writer = open_writer(&database)?;
        let archived = compact_authority(&mut writer, &authority, "v2_d14_atomic")
            .map_err(|error| format!("compact atomic usage archive: {error:?}"))?;
        if archived != observation_count as u64 {
            return Err(format!(
                "compact atomic archive archived {archived} rows, expected {observation_count}"
            ));
        }
        if filler_bytes > 0 {
            writer
                .execute(
                    "INSERT OR REPLACE INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                    rusqlite::params![RECLAMATION_FILLER_KEY, vec![0x5au8; filler_bytes]],
                )
                .map_err(|error| format!("insert reclamation filler: {error}"))?;
        }
        writer
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|error| format!("checkpoint atomic archive: {error}"))?;
        drop(writer);
    }
    archive
        .check_integrity()
        .map_err(|error| format!("integrity before close: {error:?}"))?;
    drop(archive);
    Ok(database)
}

fn archive_counts(database: &Path) -> Result<(i64, i64, i64), String> {
    let archive = CompactStore::open_existing_disk(database)
        .map_err(|error| format!("reopen atomic archive: {error:?}"))?;
    archive
        .check_integrity()
        .map_err(|error| format!("reopen integrity {:?}", std::mem::discriminant(&error)))?;
    let connection = archive.diagnostic_connection();
    let hot: i64 = connection
        .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
            row.get(0)
        })
        .map_err(|error| format!("count hot observations: {error}"))?;
    let archived_locators: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators WHERE state='archive'",
            [],
            |row| row.get(0),
        )
        .map_err(|error| format!("count archived locators: {error}"))?;
    let blocks: i64 = connection
        .query_row("SELECT COUNT(*) FROM agenturm_evidence_blocks", [], |row| {
            row.get(0)
        })
        .map_err(|error| format!("count evidence blocks: {error}"))?;
    Ok((hot, archived_locators, blocks))
}

fn verify_archive_data(database: &Path, expected_filler: Option<usize>) -> Result<(), String> {
    let archive = CompactStore::open_existing_disk(database)
        .map_err(|error| format!("open recovered archive: {error:?}"))?;
    archive
        .check_integrity()
        .map_err(|error| format!("recovered archive integrity failed: {error:?}"))?;
    let connection = archive.diagnostic_connection();
    let archived_locators: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators WHERE state='archive'",
            [],
            |row| row.get(0),
        )
        .map_err(|error| format!("count recovered archived locators: {error}"))?;
    if archived_locators <= 0 {
        return Err("recovered archive has no archived locators".to_owned());
    }
    if let Some(expected) = expected_filler {
        let filler_len: Option<i64> = connection
            .query_row(
                "SELECT length(CAST(value AS BLOB)) FROM agenturm_store_meta WHERE key=?1",
                [RECLAMATION_FILLER_KEY],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| format!("read filler length: {error}"))?;
        if filler_len != Some(expected as i64) {
            return Err(format!(
                "recovered filler length {filler_len:?} does not match {expected}"
            ));
        }
    }
    Ok(())
}

fn staging_dirs(database: &Path) -> Vec<PathBuf> {
    let Some(parent) = database.parent() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".agenturm-compact-")
        })
        .map(|entry| entry.path())
        .collect()
}

fn load_d04_child_authority(connection: &Connection) -> Result<HistoryCompactionGrant, String> {
    let row: Option<(Vec<u8>, i64, Vec<u8>, i64)> = connection
        .query_row(
            "SELECT source_fingerprint, epoch, nonce, enabled
             FROM agenturm_content_grants
             WHERE source_id=?1 AND kind='usage'",
            [ATOMIC_SOURCE],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(|error| format!("read persisted atomic grant: {error}"))?;
    let (fingerprint, epoch, nonce, enabled) =
        row.ok_or_else(|| "missing persisted atomic grant".to_owned())?;
    if enabled != 1 {
        return Err(format!("atomic grant is not enabled: {enabled}"));
    }
    let source_fingerprint: [u8; 32] = fingerprint
        .try_into()
        .map_err(|_| "atomic grant fingerprint length mismatch".to_owned())?;
    let nonce: [u8; 16] = nonce
        .try_into()
        .map_err(|_| "atomic grant nonce length mismatch".to_owned())?;
    Ok(HistoryCompactionGrant {
        source_id: ATOMIC_SOURCE.to_owned(),
        session_id: Some(ATOMIC_SESSION.to_owned()),
        target: ArchiveGrantTarget::from_metadata(MetadataGrantKind::Usage),
        source_fingerprint,
        epoch,
        nonce,
    })
}

struct D04CrashBarrier {
    listener: TcpListener,
}

impl D04CrashBarrier {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind D14 D04 crash barrier");
        listener
            .set_nonblocking(true)
            .expect("make D14 D04 crash barrier nonblocking");
        Self { listener }
    }

    fn address(&self) -> String {
        self.listener
            .local_addr()
            .expect("read D14 D04 crash barrier address")
            .to_string()
    }

    fn accept_phase(&self, child: &mut D04CrashChild) -> (TcpStream, String) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(20)))
                        .expect("set D14 D04 crash timeout");
                    let mut line = String::new();
                    BufReader::new(&stream)
                        .read_line(&mut line)
                        .expect("read D14 D04 crash phase");
                    return (stream, line.trim().to_owned());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Some(status) = child.child.try_wait().expect("check D14 D04 child") {
                        child.reaped = true;
                        panic!("D14 D04 child exited before checkpoint: {status}");
                    }
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for D14 D04 child"
                    );
                    std::thread::yield_now();
                }
                Err(error) => panic!("accept D14 D04 child checkpoint: {error}"),
            }
        }
    }
}

struct D04CrashChild {
    child: Child,
    reaped: bool,
}

impl D04CrashChild {
    fn spawn(phase: &str, database: &Path, barrier: &str) -> Self {
        let child = Command::new(std::env::current_exe().expect("locate D14 test executable"))
            .args([
                "--exact",
                "archive_lab_composition::v2_d14_atomic::v2_d14_atomic_d04_crash_child",
                "--nocapture",
            ])
            .env(D04_CHILD_POINT_ENV, phase)
            .env(D04_CHILD_DB_ENV, database)
            .env(D04_CHILD_BARRIER_ENV, barrier)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn D14 D04 crash child");
        Self {
            child,
            reaped: false,
        }
    }

    fn kill_and_wait(&mut self) -> std::process::ExitStatus {
        let _ = self.child.kill();
        let status = self.child.wait().expect("reap D14 D04 child");
        self.reaped = true;
        status
    }
}

impl Drop for D04CrashChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn assert_forcibly_killed(phase: &str, status: &std::process::ExitStatus) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            status.signal(),
            Some(9),
            "D14 child must be SIGKILLed at {phase}, got {status:?}"
        );
    }
    #[cfg(not(unix))]
    {
        assert!(
            !status.success(),
            "D14 child must be terminated at {phase}: {status}"
        );
    }
}

#[test]
fn v2_d14_atomic_d04_crash_child() {
    let Ok(phase) = env::var(D04_CHILD_POINT_ENV) else {
        return;
    };
    let point = match phase.as_str() {
        "block-insert" => D04FaultPoint::AfterBlockInsert,
        "locator-update" => D04FaultPoint::AfterLocatorUpdate,
        "hot-delete" => D04FaultPoint::AfterHotDelete,
        "postcommit" => D04FaultPoint::AfterCommit,
        other => panic!("unknown D14 D04 crash phase: {other}"),
    };
    let database = PathBuf::from(env::var_os(D04_CHILD_DB_ENV).expect("D14 D04 child database"));
    let barrier = env::var(D04_CHILD_BARRIER_ENV).expect("D14 D04 child barrier");
    let connection = Connection::open(&database).expect("open D04 child archive connection");
    let authority = load_d04_child_authority(&connection).expect("load D04 child persisted grant");
    let mut writer = connection;
    let _pause = history_compactor::test_faults::pause_at(point, barrier);
    let result =
        history_compactor::compact_one_batch(&mut writer, &authority, i64::MAX as u64, None, &[]);
    panic!("D14 D04 child passed {phase} crash point: {result:?}");
}

#[test]
fn v2_d14_atomic_process_kill_rolls_back_or_commits_d04_exactly() {
    let phases = [
        ("block-insert", D04FaultPoint::AfterBlockInsert),
        ("locator-update", D04FaultPoint::AfterLocatorUpdate),
        ("hot-delete", D04FaultPoint::AfterHotDelete),
        ("postcommit", D04FaultPoint::AfterCommit),
    ];
    for (phase, point) in phases {
        let scratch = AtomicScratch::new(phase);
        let database = create_atomic_archive(&scratch, "d04", 1, false, 0)
            .expect("seed D04 process-kill archive");
        let barrier = D04CrashBarrier::new();
        let mut child = D04CrashChild::spawn(phase, &database, &barrier.address());
        let (stream, observed_phase) = barrier.accept_phase(&mut child);
        assert_eq!(
            observed_phase, phase,
            "D14 D04 child reached expected phase"
        );
        let status = child.kill_and_wait();
        drop(stream);
        assert_forcibly_killed(phase, &status);

        let (hot, archived, blocks) =
            archive_counts(&database).expect("reopen D04 database after process kill");
        if point == D04FaultPoint::AfterCommit {
            assert_eq!(
                (hot, archived, blocks),
                (0, 1, 1),
                "{phase} must leave exactly one archived copy after commit"
            );
        } else {
            assert_eq!(
                (hot, archived, blocks),
                (1, 0, 0),
                "{phase} must roll back to one canonical hot copy"
            );
        }
    }
}

#[test]
fn v2_d14_atomic_reclamation_faults_preserve_and_recover_archive() {
    let scratch = AtomicScratch::new("reclamation-faults");
    let database = create_atomic_archive(&scratch, "sealed", 8, true, 1024 * 1024)
        .expect("seed compacted archive for reclamation faults");
    verify_archive_data(&database, Some(1024 * 1024)).expect("sealed archive valid");

    {
        let _fault = install_reclaim_fault(ReclaimFaultPoint::BeforeCutover);
        let report = d14_supported_reclamation(&database, false);
        assert_eq!(
            report.status,
            CompactionStatus::Error,
            "before-cutover fault must fail: {:?}",
            report.reason
        );
        assert!(
            report
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("injected D14 reclamation interruption")),
            "unexpected before-cutover reason: {:?}",
            report.reason
        );
    }
    verify_archive_data(&database, Some(1024 * 1024))
        .expect("before-cutover failure must preserve original archive");
    let report = d14_supported_reclamation(&database, false);
    assert_eq!(
        report.status,
        CompactionStatus::Ok,
        "retry after before-cutover fault must succeed: {:?}",
        report.reason
    );
    assert!(
        staging_dirs(&database).is_empty(),
        "no staging remains after recovery"
    );
    verify_archive_data(&database, Some(1024 * 1024)).expect("archive valid after recovery");

    {
        let _fault = install_reclaim_fault(ReclaimFaultPoint::AfterCutoverCommit);
        let report = d14_supported_reclamation(&database, false);
        assert_eq!(
            report.status,
            CompactionStatus::Error,
            "after-cutover fault must report failure: {:?}",
            report.reason
        );
    }
    verify_archive_data(&database, Some(1024 * 1024))
        .expect("post-cutover failure must recover committed archive");
    let report = d14_supported_reclamation(&database, false);
    assert_eq!(
        report.status,
        CompactionStatus::Ok,
        "retry after publication fault must succeed: {:?}",
        report.reason
    );
    assert!(
        staging_dirs(&database).is_empty(),
        "no staging remains after publication recovery"
    );
    verify_archive_data(&database, Some(1024 * 1024))
        .expect("archive valid after publication recovery");
}

#[test]
fn v2_d14_atomic_reclamation_preflight_rejects_insufficient_space_without_loss() {
    let scratch = AtomicScratch::new("reclamation-space");
    let database = create_atomic_archive(&scratch, "sealed", 4, true, 256 * 1024)
        .expect("seed compacted archive for space preflight");
    {
        let _space = set_space_override(Some(1));
        let report = d14_supported_reclamation(&database, false);
        assert_eq!(
            report.status,
            CompactionStatus::Error,
            "insufficient free-space preflight must reject: {:?}",
            report.reason
        );
        assert_eq!(
            report.free_space.sufficient,
            Some(false),
            "free-space report must record insufficient capacity"
        );
    }
    assert!(
        staging_dirs(&database).is_empty(),
        "rejected preflight leaves no staging"
    );
    verify_archive_data(&database, Some(256 * 1024))
        .expect("rejected preflight must preserve archive bytes and data");
}

#[test]
fn v2_d14_atomic_physical_crash_child() {
    let Ok(database) = env::var(PHYSICAL_CHILD_DB_ENV) else {
        return;
    };
    let _ = d14_supported_reclamation(Path::new(&database), false);
}

fn spawn_physical_crash_child(database: &Path) -> Child {
    Command::new(std::env::current_exe().expect("locate D14 test executable"))
        .args([
            "--exact",
            "archive_lab_composition::v2_d14_atomic::v2_d14_atomic_physical_crash_child",
            "--nocapture",
        ])
        .env(PHYSICAL_CHILD_DB_ENV, database)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn D14 physical crash child")
}

fn kill_physical_child(
    mut child: Child,
    database: &Path,
    boundary: &str,
    condition: impl Fn(&Path) -> bool,
) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if condition(database) {
            let _ = child.kill();
            return child.wait().expect("reap D14 physical crash child");
        }
        if let Some(status) = child.try_wait().expect("poll D14 physical crash child") {
            panic!("D14 physical child finished before {boundary} kill checkpoint: {status}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {boundary} boundary"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn v2_d14_atomic_process_kills_at_reclamation_and_publication_recover() {
    let filler_bytes = RECLAMATION_FILLER_BYTES;

    // Reclamation boundary: kill while the private candidate staging exists.
    let reclamation_scratch = AtomicScratch::new("reclamation-kill");
    let reclamation_db =
        create_atomic_archive(&reclamation_scratch, "sealed", 8, true, filler_bytes)
            .expect("seed archive for reclamation process kill");
    let child = spawn_physical_crash_child(&reclamation_db);
    let status = kill_physical_child(child, &reclamation_db, "reclamation", |database| {
        !staging_dirs(database).is_empty()
    });
    assert_forcibly_killed("reclamation", &status);
    verify_archive_data(&reclamation_db, Some(filler_bytes))
        .expect("reclamation kill must leave sealed archive readable and intact");
    let report = d14_supported_reclamation(&reclamation_db, false);
    assert_eq!(
        report.status,
        CompactionStatus::Ok,
        "retry after reclamation kill must succeed: {:?}",
        report.reason
    );
    assert!(
        staging_dirs(&reclamation_db).is_empty(),
        "stale reclamation staging must be cleaned by recovery"
    );
    verify_archive_data(&reclamation_db, Some(filler_bytes))
        .expect("retry after reclamation kill must preserve data");

    // Publication boundary: kill while cutover has written destination WAL.
    let publication_scratch = AtomicScratch::new("publication-kill");
    let publication_db =
        create_atomic_archive(&publication_scratch, "sealed", 8, true, filler_bytes)
            .expect("seed archive for publication process kill");
    let wal_path = PathBuf::from(format!("{}-wal", publication_db.display()));
    let child = spawn_physical_crash_child(&publication_db);
    let status = kill_physical_child(child, &publication_db, "publication", |_| {
        fs::metadata(&wal_path)
            .map(|metadata| metadata.len() > 65_536)
            .unwrap_or(false)
    });
    assert_forcibly_killed("publication", &status);
    verify_archive_data(&publication_db, Some(filler_bytes))
        .expect("publication kill must recover a consistent archive");
    let report = d14_supported_reclamation(&publication_db, false);
    assert_eq!(
        report.status,
        CompactionStatus::Ok,
        "retry after publication kill must succeed: {:?}",
        report.reason
    );
    assert!(
        staging_dirs(&publication_db).is_empty(),
        "stale publication staging must be cleaned by recovery"
    );
    verify_archive_data(&publication_db, Some(filler_bytes))
        .expect("recovery after publication kill must preserve data");
}

fn candidate_edge_usage_batch(
    source: &str,
    session: &str,
    cursor_suffix: &str,
    tokens: u64,
) -> ObservationBatch {
    ObservationBatch::new_deterministic(
        source,
        None,
        format!("d14-candidate-edge-{cursor_suffix}"),
        vec![StoredObservation {
            event_id: "shared-event".to_owned(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(session.to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: BASE_TIME_NS + D14_SEED + 71,
            kind: ObservationKind::Usage {
                input_tokens: Some(tokens),
                output_tokens: Some(1),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(tokens + 1),
            },
        }],
    )
    .expect("construct candidate edge usage batch")
}

fn candidate_source_key(archive: &CandidateStore, source: &str) -> i64 {
    archive
        .diagnostic_connection()
        .query_row(
            "SELECT source_key FROM d10_sources WHERE source_id = ?1",
            [source],
            |row| row.get(0),
        )
        .expect("lookup candidate source key")
}

fn candidate_usage_grant(
    archive: &mut CandidateStore,
    source: &str,
    session: &str,
    fingerprint: [u8; 32],
    nonce: [u8; 16],
) -> GrantHandle {
    let scope = MetadataGrantScope::new(
        ExtensionId::parse(source).expect("parse candidate edge source"),
        MetadataGrantKind::Usage,
        fingerprint,
    );
    let base = archive
        .persist_metadata_grant(&scope, 1, nonce)
        .expect("persist candidate edge grant");
    CandidateGrant {
        handle: base,
        sessions: vec![Some(session.to_owned())],
    }
    .session_handle(Some(session.to_owned()))
}

#[test]
fn v2_d14_atomic_candidate_check_integrity_binds_hot_rows_to_source_and_rejects_corrupt_exact_replay()
 {
    let scratch = AtomicScratch::new("candidate-hot-source");
    let archive_dir = scratch.root.join("archive");
    create_private_dir(&archive_dir).expect("candidate archive dir");
    let database = archive_dir.join("history.sqlite");
    let mut archive =
        CandidateStore::create_fresh(&database).expect("create candidate edge archive");
    let session = "session-atomic-candidate";
    let source_a = "fixture.candidate-a";
    let source_b = "fixture.candidate-b";

    for (source, tokens, suffix) in [(source_a, 10u64, "a"), (source_b, 99u64, "b")] {
        let batch = candidate_edge_usage_batch(source, session, suffix, tokens);
        match archive
            .admit_batch(&batch)
            .expect("admit candidate edge batch")
        {
            AdmissionOutcome::Committed { inserted: 1, .. } => {}
            other => panic!("candidate edge admission did not commit: {other:?}"),
        }
    }
    let source_key_a = candidate_source_key(&archive, source_a);
    let source_key_b = candidate_source_key(&archive, source_b);
    assert_ne!(source_key_a, source_key_b);
    archive
        .check_integrity()
        .expect("candidate integrity must bind hot payload lookups to source_key");
    let handle = candidate_usage_grant(&mut archive, source_a, session, [0x61; 32], [0x62; 16]);
    match archive
        .exact_replay(&handle, source_key_a, "shared-event", 0)
        .expect("hot exact replay before corruption")
    {
        Some(CandidateReplay::Hot { observation }) => {
            assert_eq!(observation.event_id, "shared-event");
            assert_eq!(observation.revision, 0);
        }
        other => panic!("expected hot exact replay observation, got {other:?}"),
    }

    // Replace source-a's hot payload with source-b's valid JSON payload. The
    // stored digest still belongs to source-a, so replay must verify the digest
    // before deserializing or returning it.
    archive
        .diagnostic_connection()
        .execute(
            "UPDATE d14_hot_rows
             SET payload = (
                 SELECT payload FROM d14_hot_rows
                 WHERE source_key = ?2 AND event_id = 'shared-event' AND revision = 0
             )
             WHERE source_key = ?1 AND event_id = 'shared-event' AND revision = 0",
            rusqlite::params![source_key_a, source_key_b],
        )
        .expect("tamper candidate hot payload");
    let error = archive
        .exact_replay(&handle, source_key_a, "shared-event", 0)
        .expect_err("tampered hot exact replay must be rejected");
    match error {
        CandidateError::Corrupt(message) => {
            assert!(
                message.contains("hot exact replay payload digest mismatch"),
                "unexpected corrupt error: {message}"
            );
        }
        other => panic!("expected corrupt digest error, got {other:?}"),
    }
}

#[test]
fn v2_d14_atomic_candidate_open_existing_recovers_compaction_journal() {
    let scratch = AtomicScratch::new("candidate-open-recovery");
    let archive_dir = scratch.root.join("archive");
    create_private_dir(&archive_dir).expect("candidate recovery archive dir");
    let database = archive_dir.join("history.sqlite");
    let mut archive =
        CandidateStore::create_fresh(&database).expect("create candidate recovery archive");
    let session = "session-atomic-recovery";
    let source = "fixture.candidate-recovery";
    let observations: Vec<StoredObservation> = (0..3)
        .map(|index| StoredObservation {
            event_id: format!("recovery-event-{index}"),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(session.to_owned()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: BASE_TIME_NS + D14_SEED + 100 + index as u64,
            kind: ObservationKind::Usage {
                input_tokens: Some(11 + index as u64),
                output_tokens: Some(2),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(13 + index as u64),
            },
        })
        .collect();
    let batch = ObservationBatch::new_deterministic(
        source,
        None,
        "candidate-recovery-cursor",
        observations,
    )
    .expect("construct candidate recovery batch");
    archive
        .admit_batch(&batch)
        .expect("admit candidate recovery batch");
    let scope = MetadataGrantScope::new(
        ExtensionId::parse(source).expect("parse recovery source"),
        MetadataGrantKind::Usage,
        [0x73; 32],
    );
    let base = archive
        .persist_metadata_grant(&scope, 1, [0x74; 16])
        .expect("persist recovery grant");
    let report = archive
        .compact_grant(&base, &[Some(session.to_owned())])
        .expect("compact candidate recovery session");
    assert_eq!(report.records_archived, 3);
    assert_eq!(report.blocks_written, 1);
    let source_key = candidate_source_key(&archive, source);
    let session_handle = CandidateGrant {
        handle: base,
        sessions: vec![Some(session.to_owned())],
    }
    .session_handle(Some(session.to_owned()));

    let (block_id, access_domain, grant_binding): (i64, String, Vec<u8>) = archive
        .diagnostic_connection()
        .query_row(
            "SELECT block_id, access_domain, grant_binding FROM d14_directory LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("load candidate directory row");
    archive
        .diagnostic_connection()
        .execute("DELETE FROM d14_directory", [])
        .expect("simulate interrupted directory write");
    archive
        .diagnostic_connection()
        .execute(
            "INSERT INTO d14_compaction_journal
             (source_key, source_id, access_domain, grant_binding, block_ids_json, created_at_unix_ns)
             VALUES (?1, ?2, ?3, ?4, ?5, 1)",
            rusqlite::params![
                source_key,
                source,
                access_domain,
                grant_binding,
                serde_json::to_string(&vec![block_id]).expect("encode journal block ids")
            ],
        )
        .expect("insert interrupted candidate journal");
    checkpoint_truncate(
        archive.diagnostic_connection(),
        "candidate recovery before reopen",
    )
    .expect("checkpoint candidate recovery archive");
    drop(archive);

    let restored =
        CandidateStore::open_existing(&database).expect("open existing candidate recovers journal");
    restored
        .check_integrity()
        .expect("reopened candidate recovery archive passes integrity");
    let journal_count: i64 = restored
        .diagnostic_connection()
        .query_row("SELECT COUNT(*) FROM d14_compaction_journal", [], |row| {
            row.get(0)
        })
        .expect("count candidate journals after recovery");
    let directory_count: i64 = restored
        .diagnostic_connection()
        .query_row("SELECT COUNT(*) FROM d14_directory", [], |row| row.get(0))
        .expect("count candidate directory rows after recovery");
    assert_eq!(journal_count, 0);
    assert_eq!(directory_count, 1);
    match restored
        .exact_replay(&session_handle, source_key, "recovery-event-0", 0)
        .expect("archived exact replay after open recovery")
    {
        Some(CandidateReplay::Archived {
            observation,
            block_id: replay_block,
            ..
        }) => {
            assert_eq!(observation.event_id, "recovery-event-0");
            assert_eq!(replay_block, block_id);
        }
        other => panic!("expected archived exact replay after recovery, got {other:?}"),
    }
}
