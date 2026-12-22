//! Contract tests for the restartable schema-36 migration framework (C01).

use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
    ObservationStore,
};
use agenturm_store::Store;
use agenturm_store::v2_migration::{
    MIGRATION_STATE_SCHEMA_VERSION, MigrationError, MigrationPhase, V2_FORMAT_MARKER,
    V2_SCHEMA_VERSION, V2_SOURCE_SCHEMA_VERSION, migrate_to_v2_candidate,
    migrate_to_v2_candidate_with_batch_rows, migration_state_path, open_v2_candidate,
    read_migration_state, read_migration_transitions, validate_candidate_shape,
};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const SOURCE: &str = "harness.c01-fixture";
const WAIT: Duration = Duration::from_secs(15);
static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let sequence = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let base = Path::new("/tmp/opencode/agenturm-v2-c01-tests");
        fs::create_dir_all(base).expect("create synthetic temporary root");
        let root = base.join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir(&root).expect("create isolated synthetic scratch");
        let root = fs::canonicalize(&root).expect("canonicalize isolated synthetic scratch");
        Self { root }
    }

    fn legacy_dir(&self) -> PathBuf {
        let dir = self.root.join("legacy");
        fs::create_dir(&dir).expect("create isolated legacy directory");
        dir
    }

    fn candidate_dir(&self) -> PathBuf {
        let dir = self.root.join("v2");
        fs::create_dir_all(&dir).expect("create isolated candidate directory");
        dir
    }

    fn control_dir(&self) -> PathBuf {
        let dir = self.root.join("control");
        fs::create_dir_all(&dir).expect("create isolated control directory");
        dir
    }

    fn source_db(&self) -> PathBuf {
        self.legacy_dir().join("history.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn event_id(index: usize) -> String {
    format!("v2-c01-event-{index:04}")
}

fn activity(index: usize) -> Observation {
    Observation {
        harness_id: ExtensionId::parse(SOURCE).expect("synthetic source ID"),
        event_id: event_id(index),
        revision: 0,
        identity: ObservationIdentity::session(format!("v2-c01-session-{}", index % 3)),
        observed_at_unix_ns: 1_700_000_000_000_000_000 + index as u64,
        kind: ObservationKind::Activity {
            category: "work".into(),
        },
    }
}

fn seed_source(scratch: &Scratch, observations: usize) -> PathBuf {
    let db = scratch.source_db();
    let mut store = Store::open(&db).expect("open legacy schema-35 source");
    let mut cursor: Option<String> = None;
    for (batch_index, chunk) in (0..observations).collect::<Vec<_>>().chunks(64).enumerate() {
        let rows = chunk
            .iter()
            .map(|index| activity(*index))
            .collect::<Vec<_>>();
        let next = format!("v2-c01-cursor-{batch_index}");
        let outcome = store
            .commit(SOURCE, cursor.as_deref(), &next, &rows)
            .expect("seed synthetic legacy observations");
        assert_eq!(outcome.inserted, chunk.len());
        cursor = Some(next);
    }
    drop(store);
    seal_legacy_journal(&db);
    db
}

fn seal_legacy_journal(db: &Path) {
    let connection = Connection::open(db).expect("open seeded store to seal journal");
    let mode: String = connection
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .expect("seal legacy journal mode");
    assert!(mode.eq_ignore_ascii_case("delete"));
    drop(connection);
    let _ = fs::remove_file(format!("{}-wal", db.display()));
    let _ = fs::remove_file(format!("{}-shm", db.display()));
}

fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).expect("read file for hash");
    let mut hash = Sha256::new();
    hash.update(&bytes);
    format!("{:x}", hash.finalize())
}

fn tree_hashes(root: &Path) -> BTreeMap<String, String> {
    let mut entries = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read synthetic fixture directory") {
            let entry = entry.expect("read directory entry");
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).expect("inspect fixture entry");
            let relative = path
                .strip_prefix(root)
                .expect("entry under fixture root")
                .to_string_lossy()
                .into_owned();
            if metadata.is_dir() {
                stack.push(path);
            } else if metadata.is_file() {
                entries.insert(relative, sha256_file(&path));
            } else {
                entries.insert(relative, "non-file".into());
            }
        }
    }
    entries
}

fn table_counts(path: &Path) -> BTreeMap<String, i64> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open for counts");
    let names = connection
        .prepare(
            "SELECT name FROM sqlite_schema
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("prepare table list")
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query table list")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect table list");
    let mut counts = BTreeMap::new();
    for name in names {
        let quoted = name.replace('"', "\"\"");
        let count: i64 = connection
            .query_row(&format!("SELECT COUNT(*) FROM \"{quoted}\""), [], |row| {
                row.get(0)
            })
            .expect("count fixture table");
        counts.insert(name, count);
    }
    counts
}

fn candidate_table_counts(
    candidate: &agenturm_store::v2_migration::V2Candidate,
) -> BTreeMap<String, i64> {
    let mut counts = BTreeMap::new();
    for name in candidate.table_names().expect("candidate table names") {
        let count = candidate
            .table_row_count(&name)
            .expect("candidate table count");
        counts.insert(name, i64::try_from(count).expect("count fits i64"));
    }
    counts
}

fn format_marker(connection: &Connection) -> String {
    connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key='format'",
            [],
            |row| row.get(0),
        )
        .expect("read store format marker")
}

fn assert_state_matches_transitions(
    candidate: &Path,
    state: &agenturm_store::v2_migration::MigrationState,
) {
    let transitions = read_migration_transitions(candidate, 4096).expect("read transitions");
    assert!(!transitions.is_empty());
    assert_eq!(transitions.first().unwrap().sequence, 1);
    assert_eq!(transitions.last().unwrap().sequence, state.sequence);
    assert_eq!(transitions.last().unwrap().phase, state.phase);
    assert_eq!(transitions.last().unwrap().progress, state.progress);
    assert_eq!(transitions.last().unwrap().source, state.source);
    assert_eq!(
        transitions.last().unwrap().recorded_at_unix_ns,
        state.updated_at_unix_ns
    );
    assert_eq!(transitions.last().unwrap().failed_from, state.failed_from);
    assert_eq!(transitions.last().unwrap().failure_code, state.failure_code);
    assert_eq!(state.state_schema_version, MIGRATION_STATE_SCHEMA_VERSION);
    assert_eq!(state.source.schema_version, V2_SOURCE_SCHEMA_VERSION);
    assert_eq!(state.source.schema_sha256.len(), 64);
    assert_eq!(state.source.snapshot_sha256.len(), 64);
    let mut previous_sequence = 0u64;
    let mut previous_time = 0u64;
    for transition in &transitions {
        assert_eq!(transition.sequence, previous_sequence + 1);
        assert_eq!(transition.source, state.source);
        assert!(transition.recorded_at_unix_ns >= previous_time);
        previous_sequence = transition.sequence;
        previous_time = transition.recorded_at_unix_ns;
    }
}

fn assert_source_recoverable(
    source: &Path,
    expected: &BTreeMap<String, String>,
    observations: i64,
) {
    let root = source.parent().expect("source parent");
    assert_eq!(&tree_hashes(root), expected);
    let reader = Store::open_read_only(source).expect("legacy source stays readable");
    let rows = reader
        .query_observations(&ObservationQuery::latest(10_000))
        .expect("query legacy source");
    assert_eq!(rows.observations.len() as i64, observations);
}

fn mutate_wrong_non_core_index(db: &Path) {
    let connection = Connection::open(db).expect("open synthetic db to mutate index");
    connection
        .execute_batch(
            "DROP INDEX agenturm_source_gaps;
             CREATE INDEX agenturm_source_gaps ON agenturm_observations(source_id);",
        )
        .expect("mutate non-core index shape");
}

fn mutate_wrong_non_core_column(db: &Path) {
    let connection = Connection::open(db).expect("open synthetic db to mutate column");
    connection
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             DROP TABLE agenturm_retention_state;
             CREATE TABLE agenturm_retention_state (
                 singleton INTEGER PRIMARY KEY NOT NULL CHECK(singleton = 1),
                 cutoff_unix_ns TEXT NOT NULL,
                 snapshot_offset INTEGER NOT NULL,
                 minimum_snapshot_id INTEGER NOT NULL
             );",
        )
        .expect("mutate non-core table shape");
}

#[test]
fn v2_c01_fresh() {
    let scratch = Scratch::new("fresh");
    let source = seed_source(&scratch, 0);
    let source_before = tree_hashes(source.parent().unwrap());
    let candidate = scratch.candidate_dir().join("candidate.sqlite");

    let result = migrate_to_v2_candidate(&source, &candidate).expect("fresh migration succeeds");
    assert_eq!(result.state.phase, MigrationPhase::Ready);
    assert!(!result.resumed);
    assert!(!result.already_ready);
    assert_state_matches_transitions(&candidate, &result.state);
    let transitions = read_migration_transitions(&candidate, 4096).unwrap();
    assert!(
        transitions
            .iter()
            .any(|row| row.phase == MigrationPhase::Pending)
    );
    assert!(
        transitions
            .iter()
            .any(|row| row.phase == MigrationPhase::Copying)
    );
    assert!(
        transitions
            .iter()
            .any(|row| row.phase == MigrationPhase::Verifying)
    );
    assert!(
        transitions
            .iter()
            .any(|row| row.phase == MigrationPhase::Ready)
    );

    assert_source_recoverable(&source, &source_before, 0);
    let candidate_handle = open_v2_candidate(&candidate).expect("empty V2 candidate opens");
    assert_eq!(
        candidate_handle.schema_version().unwrap(),
        V2_SCHEMA_VERSION
    );
    assert_eq!(candidate_handle.format_marker().unwrap(), V2_FORMAT_MARKER);
    assert_eq!(candidate_handle.table_names().unwrap().len(), 19);
    assert_eq!(
        candidate_handle
            .table_row_count("agenturm_observations")
            .unwrap(),
        0
    );
    candidate_handle
        .check_integrity()
        .expect("fresh candidate integrity validates");
    let read_only = Connection::open_with_flags(&candidate, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open candidate for direct shape check");
    validate_candidate_shape(&read_only).expect("fresh candidate shape validates");
    drop(read_only);

    // Negative controls: a legacy schema-35 file is not a V2 candidate, and an
    // existing candidate path is never overwritten.
    assert!(matches!(
        open_v2_candidate(&source),
        Err(MigrationError::CandidateInvalid(_))
    ));
    let before_existing = sha256_file(&candidate);
    let second_candidate = scratch.candidate_dir().join("other.sqlite");
    fs::write(&second_candidate, b"unrelated existing file").unwrap();
    let second_before = sha256_file(&second_candidate);
    assert!(matches!(
        migrate_to_v2_candidate(&source, &second_candidate),
        Err(MigrationError::InvalidInput(_))
    ));
    assert_eq!(sha256_file(&second_candidate), second_before);
    assert_eq!(sha256_file(&candidate), before_existing);
    assert!(matches!(
        migrate_to_v2_candidate(&source, &source),
        Err(MigrationError::InvalidInput(_))
    ));
}

#[test]
fn v2_c01_legacy() {
    let scratch = Scratch::new("legacy");
    let source = seed_source(&scratch, 8);
    let source_root = source.parent().unwrap().to_path_buf();
    let before = tree_hashes(&source_root);
    let source_connection = Connection::open(&source).unwrap();
    assert_eq!(
        source_connection
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        V2_SOURCE_SCHEMA_VERSION
    );
    assert_eq!(format_marker(&source_connection), V2_FORMAT_MARKER);
    drop(source_connection);

    let read_only = Store::open_read_only(&source).expect("legacy read-only open");
    let legacy_rows = read_only
        .query_observations(&ObservationQuery::latest(100))
        .unwrap();
    let legacy_ids = legacy_rows
        .observations
        .iter()
        .map(|row| row.event_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(legacy_ids.len(), 8);
    assert!(legacy_ids.contains(&event_id(0)));
    assert!(legacy_ids.contains(&event_id(7)));
    assert_eq!(tree_hashes(&source_root), before);
    drop(read_only);

    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    let result = migrate_to_v2_candidate(&source, &candidate).expect("legacy migration succeeds");
    assert_eq!(result.state.phase, MigrationPhase::Ready);
    assert_eq!(tree_hashes(&source_root), before);
    let candidate_handle = open_v2_candidate(&candidate).expect("candidate opens at 36");
    assert_eq!(
        candidate_handle.schema_version().unwrap(),
        V2_SCHEMA_VERSION
    );
    assert_eq!(candidate_handle.format_marker().unwrap(), V2_FORMAT_MARKER);
    assert_eq!(
        candidate_handle
            .table_row_count("agenturm_observations")
            .unwrap(),
        8
    );
    assert_eq!(
        candidate_table_counts(&candidate_handle),
        table_counts(&source)
    );

    let legacy_after = Store::open_read_only(&source).expect("legacy remains read-only");
    let after_rows = legacy_after
        .query_observations(&ObservationQuery::latest(100))
        .unwrap();
    assert_eq!(
        after_rows
            .observations
            .iter()
            .map(|row| row.event_id.clone())
            .collect::<Vec<_>>(),
        legacy_ids
    );
    assert_eq!(tree_hashes(&source_root), before);
}

#[test]
fn v2_c01_repeat() {
    let scratch = Scratch::new("repeat");
    let source = seed_source(&scratch, 14);
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    let first = migrate_to_v2_candidate(&source, &candidate).expect("initial migration succeeds");
    assert_eq!(first.state.phase, MigrationPhase::Ready);
    assert!(!first.already_ready);
    let state_before = read_migration_state(&candidate).unwrap();
    let candidate_hash = sha256_file(&candidate);
    let state_hash = sha256_file(&migration_state_path(&candidate));
    let handle = open_v2_candidate(&candidate).expect("candidate opens");
    let counts_before = candidate_table_counts(&handle);
    drop(handle);

    let second = migrate_to_v2_candidate(&source, &candidate).expect("completed rerun succeeds");
    assert_eq!(second.state, state_before);
    assert_eq!(second.state.phase, MigrationPhase::Ready);
    assert!(second.resumed);
    assert!(second.already_ready);
    assert_eq!(sha256_file(&candidate), candidate_hash);
    assert_eq!(sha256_file(&migration_state_path(&candidate)), state_hash);
    let handle = open_v2_candidate(&candidate).expect("repeat leaves valid candidate");
    assert_eq!(candidate_table_counts(&handle), counts_before);
    assert_eq!(counts_before, table_counts(&source));
    assert_eq!(counts_before["agenturm_observations"], 14);
    assert_eq!(
        read_migration_state(&candidate).unwrap().sequence,
        state_before.sequence
    );

    // Positive control: the fixture actually contains rows that a duplicate
    // implementation would visibly double.
    assert!(counts_before["agenturm_observations"] > 1);
}

#[test]
fn v2_c01_state() {
    // Tampered progress JSON is rejected before opening/resuming, without touching source or candidate.
    let scratch = Scratch::new("state-tamper");
    let source = seed_source(&scratch, 5);
    let source_before = tree_hashes(source.parent().unwrap());
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2).expect("seed migration");
    let candidate_before = sha256_file(&candidate);
    let state_path = migration_state_path(&candidate);
    {
        let connection = Connection::open(&state_path).unwrap();
        connection
            .execute(
                "UPDATE agenturm_v2_migration_state SET progress_json='not-json' WHERE singleton=1",
                [],
            )
            .unwrap();
    }
    let state_tampered_hash = sha256_file(&state_path);
    assert!(matches!(
        migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2),
        Err(MigrationError::StateInvalid(_))
    ));
    assert_eq!(sha256_file(&candidate), candidate_before);
    assert_eq!(sha256_file(&state_path), state_tampered_hash);
    assert_source_recoverable(&source, &source_before, 5);
    assert!(matches!(
        read_migration_state(&candidate),
        Err(MigrationError::StateInvalid(_))
    ));

    // Truncated state file fails closed.
    let truncated = scratch.candidate_dir().join("truncated.sqlite");
    let truncated_state = migration_state_path(&truncated);
    fs::write(&truncated_state, b"partial").unwrap();
    assert!(matches!(
        migrate_to_v2_candidate(&source, &truncated),
        Err(MigrationError::StateInvalid(_))
    ));
    assert_source_recoverable(&source, &source_before, 5);

    // Orphan candidate without state is refused and never overwritten.
    let orphan = scratch.candidate_dir().join("orphan.sqlite");
    fs::write(&orphan, b"orphan candidate").unwrap();
    assert!(matches!(
        migrate_to_v2_candidate(&source, &orphan),
        Err(MigrationError::InvalidInput(_))
    ));
    assert_eq!(fs::read(&orphan).unwrap(), b"orphan candidate");
}

#[test]
fn v2_c01_transitions() {
    // Intermediate transition with valid JSON but invalid progress counters.
    let scratch = Scratch::new("transition-counters");
    let source = seed_source(&scratch, 7);
    let source_before = tree_hashes(source.parent().unwrap());
    let candidate = scratch.candidate_dir().join("counters.sqlite");
    migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2).expect("seed migration");
    let state_path = migration_state_path(&candidate);
    let candidate_before = sha256_file(&candidate);
    {
        let connection = Connection::open(&state_path).unwrap();
        let (sequence, text): (i64, String) = connection
            .query_row(
                "SELECT sequence, progress_json FROM agenturm_v2_migration_transitions
                 WHERE phase='copying' ORDER BY sequence LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let mut progress: serde_json::Value = serde_json::from_str(&text).unwrap();
        progress["rows_copied"] = serde_json::json!(9_223_372_036_854_775_808_u64);
        let tampered = serde_json::to_string(&progress).unwrap();
        connection
            .execute(
                "UPDATE agenturm_v2_migration_transitions SET progress_json=?1 WHERE sequence=?2",
                rusqlite::params![tampered, sequence],
            )
            .unwrap();
    }
    assert!(matches!(
        read_migration_state(&candidate),
        Err(MigrationError::StateInvalid(_))
    ));
    assert!(matches!(
        migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2),
        Err(MigrationError::StateInvalid(_))
    ));
    assert_eq!(sha256_file(&candidate), candidate_before);
    assert_source_recoverable(&source, &source_before, 7);

    // Intermediate transition with a legal phase/progress payload in an illegal
    // phase order (pending -> ready -> copying ...).
    let scratch = Scratch::new("transition-order");
    let source = seed_source(&scratch, 6);
    let candidate = scratch.candidate_dir().join("order.sqlite");
    migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2).expect("seed migration");
    let state_path = migration_state_path(&candidate);
    {
        let connection = Connection::open(&state_path).unwrap();
        let (sequence, ready_progress): (i64, String) = connection
            .query_row(
                "SELECT sequence, progress_json FROM agenturm_v2_migration_transitions
                 WHERE phase='ready' ORDER BY sequence DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let _ = sequence;
        let (target_sequence,): (i64,) = connection
            .query_row(
                "SELECT sequence FROM agenturm_v2_migration_transitions
                 WHERE phase='copying' ORDER BY sequence LIMIT 1",
                [],
                |row| Ok((row.get(0)?,)),
            )
            .unwrap();
        connection
            .execute(
                "UPDATE agenturm_v2_migration_transitions
                 SET phase='ready', progress_json=?1 WHERE sequence=?2",
                rusqlite::params![ready_progress, target_sequence],
            )
            .unwrap();
    }
    assert!(matches!(
        read_migration_state(&candidate),
        Err(MigrationError::StateInvalid(_))
    ));
    assert!(matches!(
        migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2),
        Err(MigrationError::StateInvalid(_))
    ));

    // Failure metadata inconsistent with the preceding phase (pending -> failed
    // with failed_from=copying) is rejected even when row/JSON constraints pass.
    let scratch = Scratch::new("transition-failure");
    let source = seed_source(&scratch, 5);
    let candidate = scratch.candidate_dir().join("failure-meta.sqlite");
    migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2).expect("seed migration");
    let state_path = migration_state_path(&candidate);
    {
        let connection = Connection::open(&state_path).unwrap();
        let (target_sequence,): (i64,) = connection
            .query_row(
                "SELECT sequence FROM agenturm_v2_migration_transitions
                 WHERE phase='copying' ORDER BY sequence LIMIT 1",
                [],
                |row| Ok((row.get(0)?,)),
            )
            .unwrap();
        connection
            .execute(
                "UPDATE agenturm_v2_migration_transitions
                 SET phase='failed', failed_from='copying', failure_code='tamper'
                 WHERE sequence=?1",
                [target_sequence],
            )
            .unwrap();
    }
    assert!(matches!(
        read_migration_state(&candidate),
        Err(MigrationError::StateInvalid(_))
    ));

    // Copying table-completion transition must advance current_table.
    let scratch = Scratch::new("transition-table-completion");
    let source = seed_source(&scratch, 6);
    let candidate = scratch.candidate_dir().join("table-completion.sqlite");
    migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2).expect("seed migration");
    let state_path = migration_state_path(&candidate);
    {
        let connection = Connection::open(&state_path).unwrap();
        let rows = connection
            .prepare(
                "SELECT sequence, progress_json FROM agenturm_v2_migration_transitions
                 WHERE phase='copying' ORDER BY sequence",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let parsed = rows
            .into_iter()
            .map(|(sequence, text)| {
                (
                    sequence,
                    serde_json::from_str::<serde_json::Value>(&text).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let mut target = None;
        for window in parsed.windows(2) {
            let (prev_seq, prev) = &window[0];
            let (next_seq, next) = &window[1];
            let prev_copied = prev["tables_copied"].as_u64().unwrap();
            let next_copied = next["tables_copied"].as_u64().unwrap();
            let next_total = next["tables_total"].as_u64().unwrap();
            if next_copied == prev_copied + 1
                && next_copied < next_total
                && prev["current_table"].is_string()
                && next["current_table"].is_string()
            {
                target = Some((*prev_seq, *next_seq, prev["current_table"].clone()));
                break;
            }
        }
        let (_, next_sequence, stale_table) = target.expect("table-completion transition");
        let mut progress = parsed
            .iter()
            .find(|(sequence, _)| *sequence == next_sequence)
            .map(|(_, value)| value.clone())
            .unwrap();
        progress["current_table"] = stale_table;
        let tampered = serde_json::to_string(&progress).unwrap();
        connection
            .execute(
                "UPDATE agenturm_v2_migration_transitions SET progress_json=?1 WHERE sequence=?2",
                rusqlite::params![tampered, next_sequence],
            )
            .unwrap();
    }
    assert!(matches!(
        read_migration_state(&candidate),
        Err(MigrationError::StateInvalid(_))
    ));
}

#[test]
fn v2_c01_version() {
    // A completed schema-36 candidate has the same baseline outline as the
    // schema-35 source, but must still be rejected as a source by user_version.
    let scratch = Scratch::new("version-candidate-source");
    let source = seed_source(&scratch, 3);
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    migrate_to_v2_candidate(&source, &candidate).expect("seed migration");
    let candidate_before = sha256_file(&candidate);
    let second_candidate = scratch.candidate_dir().join("from-candidate.sqlite");
    assert!(matches!(
        migrate_to_v2_candidate(&candidate, &second_candidate),
        Err(MigrationError::UnsupportedSourceSchema(36))
    ));
    assert!(!second_candidate.exists());
    assert!(!migration_state_path(&second_candidate).exists());
    assert_eq!(sha256_file(&candidate), candidate_before);

    // Changed source user_version is rejected for completed and partial state;
    // identity hashes include user_version so version-only changes alter them.
    let scratch = Scratch::new("version-source-change");
    let source = seed_source(&scratch, 4);
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    migrate_to_v2_candidate(&source, &candidate).expect("seed migration");
    let ready = read_migration_state(&candidate).unwrap();
    {
        let connection = Connection::open(&source).unwrap();
        connection.pragma_update(None, "user_version", 34).unwrap();
    }
    let source_before = tree_hashes(source.parent().unwrap());
    assert!(matches!(
        migrate_to_v2_candidate(&source, &candidate),
        Err(MigrationError::UnsupportedSourceSchema(34))
    ));
    assert_eq!(tree_hashes(source.parent().unwrap()), source_before);
    assert_eq!(read_migration_state(&candidate).unwrap(), ready);
    assert_eq!(ready.source.schema_version, V2_SOURCE_SCHEMA_VERSION);
}

#[test]
fn v2_c01_shape() {
    // Source non-core index SQL mutation is rejected before any candidate/state is created.
    let scratch = Scratch::new("shape-source-index");
    let source = seed_source(&scratch, 4);
    mutate_wrong_non_core_index(&source);
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    assert!(matches!(
        migrate_to_v2_candidate(&source, &candidate),
        Err(MigrationError::SourceInvalid(_))
    ));
    assert!(!candidate.exists());
    assert!(!migration_state_path(&candidate).exists());

    // Source non-core column type mutation is rejected as a malformed source shape.
    let scratch = Scratch::new("shape-source-column");
    let source = seed_source(&scratch, 4);
    mutate_wrong_non_core_column(&source);
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    assert!(matches!(
        migrate_to_v2_candidate(&source, &candidate),
        Err(MigrationError::SourceInvalid(_))
    ));
    assert!(!candidate.exists());
    assert!(!migration_state_path(&candidate).exists());

    // Candidate non-core index SQL mutation fails both direct validation and opening.
    let scratch = Scratch::new("shape-candidate-index");
    let source = seed_source(&scratch, 4);
    let source_before = tree_hashes(source.parent().unwrap());
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    migrate_to_v2_candidate(&source, &candidate).expect("seed migration");
    mutate_wrong_non_core_index(&candidate);
    assert!(matches!(
        open_v2_candidate(&candidate),
        Err(MigrationError::CandidateInvalid(_))
    ));
    let read_only = Connection::open_with_flags(&candidate, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open candidate for shape check");
    assert!(matches!(
        validate_candidate_shape(&read_only),
        Err(MigrationError::CandidateInvalid(_))
    ));
    drop(read_only);
    assert!(matches!(
        migrate_to_v2_candidate(&source, &candidate),
        Err(MigrationError::CandidateInvalid(_))
    ));
    let failed = read_migration_state(&candidate).expect("failed state recorded");
    assert_eq!(failed.phase, MigrationPhase::Failed);
    assert_eq!(failed.failed_from, Some(MigrationPhase::Ready));
    assert_eq!(failed.failure_code.as_deref(), Some("candidate_invalid"));
    assert_source_recoverable(&source, &source_before, 4);

    // Candidate non-core column type mutation fails closed and records failed state.
    let scratch = Scratch::new("shape-candidate-column");
    let source = seed_source(&scratch, 4);
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    migrate_to_v2_candidate(&source, &candidate).expect("seed migration");
    mutate_wrong_non_core_column(&candidate);
    assert!(matches!(
        open_v2_candidate(&candidate),
        Err(MigrationError::CandidateInvalid(_))
    ));
    assert!(matches!(
        migrate_to_v2_candidate(&source, &candidate),
        Err(MigrationError::CandidateInvalid(_))
    ));
    let failed = read_migration_state(&candidate).expect("failed state recorded");
    assert_eq!(failed.phase, MigrationPhase::Failed);
    assert_eq!(failed.failed_from, Some(MigrationPhase::Ready));
}

struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    fn spawn(mode: &str, db: &Path, control: &Path) -> Self {
        let mut command = Command::new(env::current_exe().expect("current test binary"));
        command.args(["--exact", "v2_c01_wal_child", "--nocapture"]);
        command.env("AGENTURM_V2_C01_WAL_MODE", mode);
        command.env("AGENTURM_V2_C01_WAL_DB", db);
        command.env("AGENTURM_V2_C01_WAL_CONTROL", control);
        command.stdout(Stdio::null());
        command.stderr(Stdio::inherit());
        Self {
            child: command.spawn().expect("spawn WAL writer child"),
            reaped: false,
        }
    }

    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().expect("wait child") {
                self.reaped = true;
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                self.reaped = true;
                panic!("WAL writer child did not exit within {WAIT:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill_and_wait(&mut self) -> ExitStatus {
        let _ = self.child.kill();
        self.wait()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn wait_for_file(path: &Path, child: &mut ChildGuard) {
    let deadline = Instant::now() + WAIT;
    loop {
        if path.is_file() {
            return;
        }
        if let Some(status) = child.child.try_wait().expect("check child") {
            child.reaped = true;
            panic!("WAL writer child exited before signaling: {status}");
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {}", path.display());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_count(path: &Path, minimum: u64, child: &mut ChildGuard) {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && let Ok(count) = text.trim().parse::<u64>()
            && count >= minimum
        {
            return;
        }
        if let Some(status) = child.child.try_wait().expect("check child") {
            child.reaped = true;
            panic!("WAL writer child exited before reaching count: {status}");
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for writer count >= {minimum}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn stop_child(child: &mut ChildGuard, control: &Path) {
    fs::write(control.join("stop"), b"stop").expect("signal child stop");
    let status = child.wait();
    assert!(status.success(), "WAL writer child failed: {status}");
}

#[test]
fn v2_c01_wal_child() {
    let Ok(mode) = env::var("AGENTURM_V2_C01_WAL_MODE") else {
        return;
    };
    let db = PathBuf::from(env::var("AGENTURM_V2_C01_WAL_DB").expect("child db"));
    let control = PathBuf::from(env::var("AGENTURM_V2_C01_WAL_CONTROL").expect("child control"));
    let mut store = Store::open(&db).expect("child opens live WAL writer");
    match mode.as_str() {
        "idle" => {
            let rows = (0..4)
                .map(|index| Observation {
                    harness_id: ExtensionId::parse(SOURCE).unwrap(),
                    event_id: format!("v2-c01-wal-child-{index}"),
                    revision: 0,
                    identity: ObservationIdentity::session(format!("wal-child-session-{index}")),
                    observed_at_unix_ns: 1_700_000_100_000_000_000 + index as u64,
                    kind: ObservationKind::Activity {
                        category: "wal".into(),
                    },
                })
                .collect::<Vec<_>>();
            let cursor = store.source_cursor(SOURCE).unwrap();
            store
                .commit(SOURCE, cursor.as_deref(), "v2-c01-wal-child-ready", &rows)
                .expect("child commit WAL rows");
            fs::write(control.join("ready"), b"ready").unwrap();
            while !control.join("stop").is_file() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        "concurrent" => {
            fs::write(control.join("ready"), b"ready").unwrap();
            let mut batch = 0u64;
            while !control.join("stop").is_file() {
                let rows = [
                    Observation {
                        harness_id: ExtensionId::parse(SOURCE).unwrap(),
                        event_id: format!("v2-c01-concurrent-{batch:04}-a"),
                        revision: 0,
                        identity: ObservationIdentity::session("wal-concurrent-session"),
                        observed_at_unix_ns: 1_700_000_200_000_000_000 + batch * 2,
                        kind: ObservationKind::Activity {
                            category: "concurrent".into(),
                        },
                    },
                    Observation {
                        harness_id: ExtensionId::parse(SOURCE).unwrap(),
                        event_id: format!("v2-c01-concurrent-{batch:04}-b"),
                        revision: 0,
                        identity: ObservationIdentity::session("wal-concurrent-session"),
                        observed_at_unix_ns: 1_700_000_200_000_000_001 + batch * 2,
                        kind: ObservationKind::Activity {
                            category: "concurrent".into(),
                        },
                    },
                ];
                let cursor = store.source_cursor(SOURCE).unwrap();
                store
                    .commit(
                        SOURCE,
                        cursor.as_deref(),
                        &format!("v2-c01-concurrent-cursor-{batch}"),
                        &rows,
                    )
                    .expect("child concurrent commit");
                batch += 1;
                fs::write(control.join("count"), batch.to_string()).unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
            fs::write(control.join("final-count"), batch.to_string()).unwrap();
        }
        _ => panic!("unknown child mode {mode}"),
    }
}

#[test]
fn v2_c01_symlink_temp_child() {
    let Ok(source) = env::var("AGENTURM_V2_C01_SYMLINK_TEMP_SOURCE") else {
        return;
    };
    let source = PathBuf::from(source);
    let candidate = PathBuf::from(
        env::var("AGENTURM_V2_C01_SYMLINK_TEMP_CANDIDATE")
            .expect("symlink temp child candidate path"),
    );
    let result = migrate_to_v2_candidate(&source, &candidate)
        .expect("migration with symlinked temp ancestor succeeds");
    assert_eq!(result.state.phase, MigrationPhase::Ready);
}

#[cfg(unix)]
#[test]
fn v2_c01_symlink_temp() {
    let scratch = Scratch::new("symlink-temp");
    let source = seed_source(&scratch, 3);
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    let tmp = scratch.root.join("tmp");
    fs::create_dir(&tmp).expect("create synthetic temp directory");
    let tmp_alias = scratch.root.join("tmp-alias");
    std::os::unix::fs::symlink(&tmp, &tmp_alias).expect("create symlinked temp ancestor");

    let output = Command::new(env::current_exe().expect("current test binary"))
        .args(["--exact", "v2_c01_symlink_temp_child", "--nocapture"])
        .env("TMPDIR", &tmp_alias)
        .env("AGENTURM_V2_C01_SYMLINK_TEMP_SOURCE", &source)
        .env("AGENTURM_V2_C01_SYMLINK_TEMP_CANDIDATE", &candidate)
        .output()
        .expect("spawn symlink temp child");
    assert!(
        output.status.success(),
        "migration with symlinked TMPDIR failed: status={:?} stdout={:?} stderr={:?}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let handle =
        open_v2_candidate(&candidate).expect("candidate opens after symlink temp migration");
    assert_eq!(
        handle
            .table_row_count("agenturm_observations")
            .expect("candidate observation count"),
        3
    );
    assert_eq!(
        fs::read_dir(&tmp)
            .expect("read synthetic temp directory")
            .count(),
        0,
        "snapshot temporary directory must be cleaned up"
    );
}

#[test]
fn v2_c01_wal_snapshot() {
    let scratch = Scratch::new("wal-snapshot");
    let source = seed_source(&scratch, 2);
    let control = scratch.control_dir();
    let mut child = ChildGuard::spawn("idle", &source, &control);
    wait_for_file(&control.join("ready"), &mut child);

    let source_before = tree_hashes(source.parent().unwrap());
    assert!(
        source_before.keys().any(|name| name.ends_with("-wal")),
        "child writer must leave live WAL frames"
    );
    assert!(
        source_before.keys().any(|name| name.ends_with("-shm")),
        "child writer must hold live SHM"
    );
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    let result = migrate_to_v2_candidate(&source, &candidate).expect("live WAL migration succeeds");
    assert_eq!(result.state.phase, MigrationPhase::Ready);
    assert_eq!(
        tree_hashes(source.parent().unwrap()),
        source_before,
        "migration must not create or mutate caller WAL/SHM files"
    );
    let handle = open_v2_candidate(&candidate).expect("WAL candidate opens");
    assert_eq!(
        handle
            .table_row_count("agenturm_observations")
            .expect("candidate observation count"),
        6,
        "candidate snapshot must include committed rows held in the live WAL"
    );
    stop_child(&mut child, &control);
    assert_eq!(
        candidate_table_counts(&handle),
        table_counts(&source),
        "candidate table counts match the live source snapshot"
    );
}

#[test]
fn v2_c01_wal_stale_shm() {
    // A leftover SHM with no active writer cannot be snapshotted safely through
    // the live WAL path; it must fail closed rather than fall back to byte copy.
    let scratch = Scratch::new("wal-stale-shm");
    let source = seed_source(&scratch, 2);
    let control = scratch.control_dir();
    let mut child = ChildGuard::spawn("idle", &source, &control);
    wait_for_file(&control.join("ready"), &mut child);
    let _ = child.kill_and_wait();
    let source_before = tree_hashes(source.parent().unwrap());
    assert!(
        source_before.keys().any(|name| name.ends_with("-wal")),
        "killed writer must leave a WAL sidecar"
    );
    assert!(
        source_before.keys().any(|name| name.ends_with("-shm")),
        "killed writer must leave a SHM sidecar"
    );
    // Make SHM unreadable so the SQLite readonly_shm snapshot fails closed;
    // a stale byte-copy fallback must not be used to synthesize a snapshot.
    let shm_path = PathBuf::from(format!("{}-shm", source.display()));
    #[cfg(unix)]
    {
        fs::set_permissions(&shm_path, fs::Permissions::from_mode(0o000))
            .expect("make stale SHM unreadable");
    }
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    let result = migrate_to_v2_candidate(&source, &candidate);
    #[cfg(unix)]
    {
        fs::set_permissions(&shm_path, fs::Permissions::from_mode(0o600))
            .expect("restore stale SHM permissions");
    }
    assert!(
        matches!(
            result,
            Err(MigrationError::SourceInvalid(_) | MigrationError::SourceBusy(_))
        ),
        "unexpected stale-SHM result: {result:?}"
    );
    assert!(!candidate.exists());
    assert!(!migration_state_path(&candidate).exists());
    assert_eq!(tree_hashes(source.parent().unwrap()), source_before);
}

#[test]
fn v2_c01_wal_concurrent() {
    let scratch = Scratch::new("wal-concurrent");
    let initial = 4usize;
    let source = seed_source(&scratch, initial);
    let control = scratch.control_dir();
    let mut child = ChildGuard::spawn("concurrent", &source, &control);
    wait_for_file(&control.join("ready"), &mut child);
    wait_for_count(&control.join("count"), 5, &mut child);

    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    let result = migrate_to_v2_candidate(&source, &candidate)
        .expect("concurrent WAL migration succeeds with consistent snapshot");
    assert_eq!(result.state.phase, MigrationPhase::Ready);
    stop_child(&mut child, &control);
    let final_batches: u64 = fs::read_to_string(control.join("final-count"))
        .expect("child final count")
        .trim()
        .parse()
        .expect("final count integer");
    assert!(final_batches >= 5);
    let handle = open_v2_candidate(&candidate).expect("concurrent candidate opens");
    let candidate_rows = handle
        .table_row_count("agenturm_observations")
        .expect("candidate observation count");
    assert!(
        candidate_rows >= initial as u64 + 10,
        "snapshot must include rows committed before migration started: {candidate_rows}"
    );
    assert!(
        candidate_rows <= initial as u64 + final_batches * 2,
        "snapshot cannot contain rows that were never committed: {candidate_rows}"
    );
    assert_eq!(
        (candidate_rows - initial as u64) % 2,
        0,
        "snapshot must contain complete two-row transactions, never a torn pair"
    );
    handle
        .check_integrity()
        .expect("concurrent candidate integrity validates");

    let reader =
        Store::open_read_only(&source).expect("source remains recoverable after writer exits");
    let source_rows = reader
        .query_observations(&ObservationQuery::latest(1_000))
        .expect("query source after writer exits")
        .observations
        .len() as u64;
    assert_eq!(source_rows, initial as u64 + final_batches * 2);
}
