//! Contract tests for the restartable schema-36 migration framework (C01).

#[allow(dead_code)]
#[path = "../src/v2_migration.rs"]
mod v2_migration;

use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
    ObservationStore,
};
use agenturm_store::Store;
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use v2_migration::test_faults::{FaultAction, FaultPoint, install as install_fault};
use v2_migration::{
    MIGRATION_STATE_SCHEMA_VERSION, MigrationError, MigrationPhase, V2_FORMAT_MARKER,
    V2_SCHEMA_VERSION, V2_SOURCE_SCHEMA_VERSION, migrate_to_v2_candidate,
    migrate_to_v2_candidate_with_batch_rows, migration_state_path, open_v2_candidate,
    read_migration_state, read_migration_transitions, validate_candidate_shape,
};

const SOURCE: &str = "harness.c01-fixture";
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
    // Seal the synthetic legacy fixture in rollback-journal mode, matching an
    // offline read-only legacy history with no live WAL writer.
    let connection = Connection::open(&db).expect("open seeded store to seal journal");
    let mode: String = connection
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .expect("seal legacy journal mode");
    assert!(mode.eq_ignore_ascii_case("delete"));
    drop(connection);
    let _ = fs::remove_file(db.with_extension("sqlite-wal"));
    let _ = fs::remove_file(db.with_extension("sqlite-shm"));
    // The synthetic store is complete before migration starts.
    db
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
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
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

fn pragma_i64(connection: &Connection, pragma: &str) -> i64 {
    connection
        .pragma_query_value(None, pragma, |row| row.get(0))
        .expect("read pragma")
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
    scratch: &Scratch,
    candidate: &Path,
    state: &v2_migration::MigrationState,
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
    let listed = scratch.root.join("unused");
    assert!(!listed.exists());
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
    assert_state_matches_transitions(&scratch, &candidate, &result.state);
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
    let candidate_connection = open_v2_candidate(&candidate).expect("empty V2 candidate opens");
    assert_eq!(
        pragma_i64(&candidate_connection, "user_version"),
        V2_SCHEMA_VERSION
    );
    assert_eq!(format_marker(&candidate_connection), V2_FORMAT_MARKER);
    let observations: i64 = candidate_connection
        .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(observations, 0);
    validate_candidate_shape(&candidate_connection).expect("fresh candidate shape validates");
    let candidate_tables: i64 = candidate_connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(candidate_tables, 19);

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
        pragma_i64(&source_connection, "user_version"),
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
    assert_eq!(table_counts(&source), table_counts(&candidate));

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

    let candidate_connection = open_v2_candidate(&candidate).expect("candidate opens at 36");
    assert_eq!(
        pragma_i64(&candidate_connection, "user_version"),
        V2_SCHEMA_VERSION
    );
    assert_eq!(format_marker(&candidate_connection), V2_FORMAT_MARKER);
    let candidate_count: i64 = candidate_connection
        .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(candidate_count, 8);
}

#[test]
fn v2_c01_resume() {
    let scratch = Scratch::new("resume");
    let source = seed_source(&scratch, 11);
    let source_before = tree_hashes(source.parent().unwrap());
    let candidate = scratch.candidate_dir().join("candidate.sqlite");

    {
        let _guard = install_fault(FaultPoint::DuringCopyingRows, FaultAction::Interrupt);
        let interrupted = migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2)
            .expect_err("copy interruption must not complete");
        assert!(matches!(interrupted, MigrationError::InjectedFailure));
    }
    let partial = read_migration_state(&candidate).expect("partial state is valid");
    assert_eq!(partial.phase, MigrationPhase::Copying);
    assert!(partial.progress.rows_copied > 0);
    assert!(partial.progress.current_table.is_some());
    assert!(partial.progress.copy_cursor.is_some());
    assert_state_matches_transitions(&scratch, &candidate, &partial);
    assert_source_recoverable(&source, &source_before, 11);

    let resumed = migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2)
        .expect("partial migration resumes");
    assert_eq!(resumed.state.phase, MigrationPhase::Ready);
    assert!(resumed.resumed);
    assert!(!resumed.already_ready);
    assert!(resumed.state.sequence > partial.sequence);
    assert_state_matches_transitions(&scratch, &candidate, &resumed.state);
    assert_eq!(table_counts(&source), table_counts(&candidate));
    assert_eq!(table_counts(&candidate)["agenturm_observations"], 11);
    assert_source_recoverable(&source, &source_before, 11);
    open_v2_candidate(&candidate).expect("resumed candidate validates");

    // Negative control: an invalid batch budget is refused without mutating state.
    let before_state = read_migration_state(&candidate).unwrap();
    assert!(matches!(
        migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 0),
        Err(MigrationError::InvalidInput(_))
    ));
    assert_eq!(read_migration_state(&candidate).unwrap(), before_state);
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
    let counts_before = table_counts(&candidate);

    let second = migrate_to_v2_candidate(&source, &candidate).expect("completed rerun succeeds");
    assert_eq!(second.state, state_before);
    assert_eq!(second.state.phase, MigrationPhase::Ready);
    assert!(second.resumed);
    assert!(second.already_ready);
    assert_eq!(sha256_file(&candidate), candidate_hash);
    assert_eq!(sha256_file(&migration_state_path(&candidate)), state_hash);
    assert_eq!(table_counts(&candidate), counts_before);
    assert_eq!(counts_before, table_counts(&source));
    assert_eq!(counts_before["agenturm_observations"], 14);
    assert_eq!(
        read_migration_state(&candidate).unwrap().sequence,
        state_before.sequence
    );
    open_v2_candidate(&candidate).expect("repeat leaves valid candidate");

    // Positive control: the fixture actually contains rows that a duplicate
    // implementation would visibly double.
    assert!(counts_before["agenturm_observations"] > 1);
}

#[test]
fn v2_c01_failure() {
    // A recorded copying failure leaves the source intact and resumes exactly once.
    let scratch = Scratch::new("failure");
    let source = seed_source(&scratch, 9);
    let source_before = tree_hashes(source.parent().unwrap());
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    {
        let _guard = install_fault(FaultPoint::DuringCopyingRows, FaultAction::Fail);
        assert!(matches!(
            migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2),
            Err(MigrationError::InjectedFailure)
        ));
    }
    let failed = read_migration_state(&candidate).expect("failed state recorded");
    assert_eq!(failed.phase, MigrationPhase::Failed);
    assert_eq!(failed.failed_from, Some(MigrationPhase::Copying));
    assert!(failed.failure_code.is_some());
    assert_state_matches_transitions(&scratch, &candidate, &failed);
    assert_source_recoverable(&source, &source_before, 9);
    let resumed = migrate_to_v2_candidate(&source, &candidate).expect("failed copy resumes");
    assert_eq!(resumed.state.phase, MigrationPhase::Ready);
    assert_eq!(table_counts(&source), table_counts(&candidate));
    assert_source_recoverable(&source, &source_before, 9);

    // Changed source refuses stale resume, records failed state, and remains recoverable.
    let scratch_changed = Scratch::new("failure-changed");
    let changed_source = seed_source(&scratch_changed, 8);
    let candidate_changed = scratch_changed.candidate_dir().join("changed.sqlite");
    {
        let _guard = install_fault(FaultPoint::DuringCopyingRows, FaultAction::Interrupt);
        assert!(matches!(
            migrate_to_v2_candidate_with_batch_rows(&changed_source, &candidate_changed, 2),
            Err(MigrationError::InjectedFailure)
        ));
    }
    let partial = read_migration_state(&candidate_changed).unwrap();
    assert_eq!(partial.phase, MigrationPhase::Copying);
    {
        let mut store = Store::open(&changed_source).expect("synthetic source writable");
        let cursor = store.source_cursor(SOURCE).unwrap();
        let outcome = store
            .commit(
                SOURCE,
                cursor.as_deref(),
                "v2-c01-post-interrupt-cursor",
                &[activity(100)],
            )
            .expect("mutate source after interruption");
        assert_eq!(outcome.inserted, 1);
    }
    let changed_before = tree_hashes(changed_source.parent().unwrap());
    assert!(matches!(
        migrate_to_v2_candidate_with_batch_rows(&changed_source, &candidate_changed, 2),
        Err(MigrationError::SourceChanged)
    ));
    assert_eq!(
        tree_hashes(changed_source.parent().unwrap()),
        changed_before
    );
    let refused = read_migration_state(&candidate_changed).unwrap();
    assert_eq!(refused.phase, MigrationPhase::Failed);
    assert_eq!(refused.failed_from, Some(MigrationPhase::Copying));
    assert_eq!(refused.failure_code.as_deref(), Some("source_changed"));
    assert_eq!(refused.source, partial.source);
    assert_eq!(
        Store::open_read_only(&changed_source)
            .unwrap()
            .query_observations(&ObservationQuery::latest(100))
            .unwrap()
            .observations
            .len(),
        9
    );

    // Corrupt/partial candidate fails closed and records failed state without touching source.
    let scratch_corrupt = Scratch::new("failure-corrupt");
    let corrupt_source = seed_source(&scratch_corrupt, 6);
    let corrupt_before = tree_hashes(corrupt_source.parent().unwrap());
    let corrupt_candidate = scratch_corrupt.candidate_dir().join("corrupt.sqlite");
    {
        let _guard = install_fault(FaultPoint::AfterCopying, FaultAction::CorruptCandidate);
        assert!(matches!(
            migrate_to_v2_candidate(&corrupt_source, &corrupt_candidate),
            Err(MigrationError::CandidateInvalid(_))
        ));
    }
    let corrupt_state = read_migration_state(&corrupt_candidate).unwrap();
    assert_eq!(corrupt_state.phase, MigrationPhase::Failed);
    assert_eq!(corrupt_state.failed_from, Some(MigrationPhase::Verifying));
    assert_eq!(
        corrupt_state.failure_code.as_deref(),
        Some("candidate_invalid")
    );
    assert_source_recoverable(&corrupt_source, &corrupt_before, 6);
    assert!(matches!(
        migrate_to_v2_candidate(&corrupt_source, &corrupt_candidate),
        Err(MigrationError::CandidateInvalid(_))
    ));
    assert_source_recoverable(&corrupt_source, &corrupt_before, 6);
    assert_eq!(
        read_migration_state(&corrupt_candidate).unwrap().phase,
        MigrationPhase::Failed
    );
}

#[test]
fn v2_c01_phases() {
    let cases = [
        (
            FaultPoint::AfterPending,
            FaultAction::Fail,
            MigrationPhase::Pending,
        ),
        (
            FaultPoint::AfterPending,
            FaultAction::Interrupt,
            MigrationPhase::Pending,
        ),
        (
            FaultPoint::DuringCopying,
            FaultAction::Interrupt,
            MigrationPhase::Copying,
        ),
        (
            FaultPoint::DuringCopyingRows,
            FaultAction::Fail,
            MigrationPhase::Copying,
        ),
        (
            FaultPoint::AfterCopying,
            FaultAction::Fail,
            MigrationPhase::Verifying,
        ),
        (
            FaultPoint::DuringVerifying,
            FaultAction::Interrupt,
            MigrationPhase::Verifying,
        ),
        (
            FaultPoint::AfterVerifying,
            FaultAction::Fail,
            MigrationPhase::Verifying,
        ),
        (
            FaultPoint::AfterVerifying,
            FaultAction::Interrupt,
            MigrationPhase::Verifying,
        ),
    ];
    for (index, (point, action, expected_from)) in cases.into_iter().enumerate() {
        let scratch = Scratch::new(&format!("phase-{index}"));
        let source = seed_source(&scratch, 6);
        let source_before = tree_hashes(source.parent().unwrap());
        let candidate = scratch.candidate_dir().join("candidate.sqlite");
        {
            let _guard = install_fault(point, action);
            assert!(
                matches!(
                    migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2),
                    Err(MigrationError::InjectedFailure)
                ),
                "case {index} must inject failure"
            );
        }
        let interrupted =
            read_migration_state(&candidate).expect("state valid after injected failure");
        match action {
            FaultAction::Fail => {
                assert_eq!(interrupted.phase, MigrationPhase::Failed, "case {index}");
                assert_eq!(interrupted.failed_from, Some(expected_from), "case {index}");
                assert!(interrupted.failure_code.is_some(), "case {index}");
            }
            FaultAction::Interrupt => {
                assert_eq!(interrupted.phase, expected_from, "case {index}");
                assert!(interrupted.failed_from.is_none(), "case {index}");
            }
            FaultAction::CorruptCandidate => unreachable!(),
        }
        assert_source_recoverable(&source, &source_before, 6);
        let resumed = migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2)
            .unwrap_or_else(|error| panic!("case {index} did not resume: {error}"));
        assert_eq!(resumed.state.phase, MigrationPhase::Ready, "case {index}");
        assert!(resumed.resumed, "case {index}");
        assert_eq!(
            table_counts(&source),
            table_counts(&candidate),
            "case {index}"
        );
        assert_source_recoverable(&source, &source_before, 6);
        assert_state_matches_transitions(&scratch, &candidate, &resumed.state);
    }
}

#[test]
fn v2_c01_state() {
    // Tampered progress JSON is rejected before opening/resuming, without touching source or candidate.
    let scratch = Scratch::new("state-tamper");
    let source = seed_source(&scratch, 5);
    let source_before = tree_hashes(source.parent().unwrap());
    let candidate = scratch.candidate_dir().join("candidate.sqlite");
    {
        let _guard = install_fault(FaultPoint::DuringCopyingRows, FaultAction::Interrupt);
        assert!(migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2).is_err());
    }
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
