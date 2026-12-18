//! Contract tests for Storage V2 source/session identity dictionaries (C02).

#[path = "../src/v2_identity.rs"]
mod v2_identity;

use agenturm_store::{
    ObservationBatch, ObservationIdentity, ObservationKind, Store, StoredObservation, StoredScope,
};
use rusqlite::{Connection, TransactionBehavior, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use v2_identity::{BackfillReport, IdentityError, IdentityStorageMetadata, SessionKey, SourceKey};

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
        let base = Path::new("/tmp/opencode/agenturm-v2-c02-tests");
        fs::create_dir_all(base).expect("create synthetic temporary root");
        let root = base.join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir(&root).expect("create isolated synthetic scratch");
        Self { root }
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

fn memory_db() -> Connection {
    let connection = Connection::open_in_memory().expect("open synthetic memory store");
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .expect("enable foreign keys");
    v2_identity::create_schema(&connection).expect("create identity dictionary schema");
    v2_identity::validate_schema(&connection).expect("validate identity dictionary schema");
    connection
}

fn count_rows(connection: &Connection, table: &str) -> i64 {
    connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count synthetic dictionary rows")
}

fn session_observation(
    event_id: &str,
    session_id: &str,
    observed_at_unix_ns: u64,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.into(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id.into()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns,
        kind: ObservationKind::Activity {
            category: "work".into(),
        },
    }
}

fn source_observation(event_id: &str, observed_at_unix_ns: u64) -> StoredObservation {
    StoredObservation {
        event_id: event_id.into(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Source,
            session_id: None,
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns,
        kind: ObservationKind::Diagnostic {
            code: "possible_source_gap".into(),
            severity: "info".into(),
        },
    }
}

fn store_accepts_pair(source_id: &str, session_id: &str) -> bool {
    ObservationBatch::new_deterministic(
        source_id,
        None,
        "cursor-store-parity",
        vec![session_observation("event-store-parity", session_id, 1)],
    )
    .is_ok()
}

fn create_observations_table(connection: &Connection) {
    connection
        .execute_batch(
            "CREATE TABLE agenturm_observations (
                source_id TEXT NOT NULL,
                event_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                session_id TEXT,
                PRIMARY KEY (source_id, event_id, revision)
            );",
        )
        .expect("create synthetic observations table");
}

#[test]
fn v2_c02_collision() {
    let mut connection = memory_db();
    let (source_alpha, source_beta, shared_alpha, shared_beta, case_variant) = {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin collision transaction");
        let source_alpha =
            v2_identity::intern_source(&transaction, "harness.alpha").expect("intern alpha source");
        let source_beta =
            v2_identity::intern_source(&transaction, "harness.beta").expect("intern beta source");
        assert_ne!(source_alpha, source_beta);

        let shared_alpha =
            v2_identity::intern_session(&transaction, source_alpha, "shared-session")
                .expect("intern alpha shared session");
        let shared_beta = v2_identity::intern_session(&transaction, source_beta, "shared-session")
            .expect("intern beta shared session");
        assert_ne!(
            shared_alpha, shared_beta,
            "the same external session under two sources must use distinct keys"
        );

        let case_variant =
            v2_identity::intern_session(&transaction, source_alpha, "Shared-Session")
                .expect("intern case-distinct session");
        assert_ne!(
            shared_alpha, case_variant,
            "binary comparison must keep distinct case forms separate"
        );

        assert_eq!(
            v2_identity::intern_optional_session(&transaction, source_alpha, None)
                .expect("absent session remains absent"),
            None
        );
        assert!(matches!(
            v2_identity::intern_optional_session(&transaction, source_alpha, Some("")),
            Err(IdentityError::InvalidSessionId)
        ));

        transaction.commit().expect("commit collision transaction");
        (
            source_alpha,
            source_beta,
            shared_alpha,
            shared_beta,
            case_variant,
        )
    };

    assert_eq!(
        v2_identity::source_id(&connection, source_alpha).unwrap(),
        "harness.alpha"
    );
    assert_eq!(
        v2_identity::source_id(&connection, source_beta).unwrap(),
        "harness.beta"
    );
    assert_eq!(
        v2_identity::session_id(&connection, source_alpha, shared_alpha).unwrap(),
        "shared-session"
    );
    assert_eq!(
        v2_identity::session_id(&connection, source_beta, shared_beta).unwrap(),
        "shared-session"
    );
    assert_eq!(
        v2_identity::session_id(&connection, source_alpha, case_variant).unwrap(),
        "Shared-Session"
    );
    assert!(matches!(
        v2_identity::session_id(&connection, source_beta, shared_alpha),
        Err(IdentityError::UnknownSessionKey)
    ));
    assert_eq!(
        v2_identity::lookup_source(&connection, "harness.alpha").unwrap(),
        Some(source_alpha)
    );
    assert_eq!(
        v2_identity::lookup_session(&connection, source_beta, "shared-session").unwrap(),
        Some(shared_beta)
    );

    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 2);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 3);

    // Negative uniqueness controls: direct duplicate inserts must fail, and
    // source uniqueness is byte-exact.
    assert!(
        connection
            .execute(
                "INSERT INTO agenturm_v2_source_keys(source_id) VALUES (?1)",
                params!["harness.alpha".as_bytes()],
            )
            .is_err()
    );
    assert!(
        connection
            .execute(
                "INSERT INTO agenturm_v2_session_keys(source_key, session_id) VALUES (?1, ?2)",
                params![source_alpha.sql_value(), "shared-session".as_bytes()],
            )
            .is_err()
    );
}

#[test]
fn v2_c02_repeat() {
    let mut connection = memory_db();
    let (source, session) = {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin repeat transaction");
        let first_source =
            v2_identity::intern_source(&transaction, "harness.repeat").expect("first source");
        let second_source =
            v2_identity::intern_source(&transaction, "harness.repeat").expect("repeated source");
        assert_eq!(first_source, second_source);

        let first_session =
            v2_identity::intern_session(&transaction, first_source, "session-repeat")
                .expect("first session");
        let second_session =
            v2_identity::intern_session(&transaction, first_source, "session-repeat")
                .expect("repeated session");
        assert_eq!(first_session, second_session);

        let (pair_source, pair_session) = v2_identity::intern_source_session(
            &transaction,
            "harness.repeat",
            Some("session-repeat"),
        )
        .expect("repeated pair");
        assert_eq!(pair_source, first_source);
        assert_eq!(pair_session, Some(first_session));

        let (absent_source, absent_session) =
            v2_identity::intern_source_session(&transaction, "harness.repeat", None)
                .expect("absent session pair");
        assert_eq!(absent_source, first_source);
        assert_eq!(absent_session, None);
        assert_eq!(
            v2_identity::intern_optional_session(&transaction, first_source, None).unwrap(),
            None
        );
        assert!(matches!(
            v2_identity::intern_optional_session(&transaction, first_source, Some("")),
            Err(IdentityError::InvalidSessionId)
        ));
        transaction.commit().expect("commit repeat transaction");
        (first_source, first_session)
    };

    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 1);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 1);

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin repeat-after-commit transaction");
    assert_eq!(
        v2_identity::intern_source(&transaction, "harness.repeat").unwrap(),
        source
    );
    assert_eq!(
        v2_identity::intern_session(&transaction, source, "session-repeat").unwrap(),
        session
    );
    assert_eq!(
        v2_identity::lookup_source(&transaction, "harness.repeat").unwrap(),
        Some(source)
    );
    assert_eq!(
        v2_identity::lookup_session(&transaction, source, "session-repeat").unwrap(),
        Some(session)
    );
    assert_eq!(
        v2_identity::lookup_optional_session(&transaction, source, None).unwrap(),
        None
    );
    assert_eq!(
        v2_identity::lookup_optional_session(&transaction, source, Some("session-repeat")).unwrap(),
        Some(session)
    );
    assert_eq!(
        v2_identity::lookup_session(&transaction, source, "absent-session").unwrap(),
        None
    );
    assert_eq!(
        v2_identity::lookup_source(&transaction, "harness.absent").unwrap(),
        None
    );
    transaction.commit().expect("commit repeat-after-commit");

    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 1);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 1);
    assert_eq!(
        v2_identity::optional_session_id(&connection, source, Some(session)).unwrap(),
        Some("session-repeat".to_string())
    );
    assert_eq!(
        v2_identity::optional_session_id(&connection, source, None).unwrap(),
        None
    );

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin optional repeat transaction");
    assert_eq!(
        v2_identity::intern_optional_session(&transaction, source, Some("session-repeat")).unwrap(),
        Some(session)
    );
    transaction.commit().expect("commit optional repeat");
    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 1);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 1);
}

#[test]
fn v2_c02_unicode() {
    let mut connection = memory_db();
    let max_source = format!("s{}", "a".repeat(95));
    let max_session = format!("T{}", "b".repeat(511));
    assert_eq!(max_source.len(), v2_identity::SOURCE_ID_MAX_BYTES);
    assert_eq!(max_session.len(), v2_identity::SESSION_ID_MAX_BYTES);

    let valid_pairs = [
        (max_source.clone(), max_session.clone()),
        (
            "harness.unicode".to_string(),
            "Mixed.Case_0:1/-9".to_string(),
        ),
        ("A1._:/-z".to_string(), "a".to_string()),
    ];

    let invalid_sessions = vec![
        String::new(),
        ".leading".into(),
        "-leading".into(),
        "_leading".into(),
        "has space".into(),
        "has\0nul".into(),
        "line\nbreak".into(),
        "semi;colon".into(),
        "at@sign".into(),
        "back\\slash".into(),
        "tick`".into(),
        // Existing store validation is ASCII-only: valid Rust UTF-8 multibyte
        // strings are refused exactly as the baseline store refuses them.
        "café".into(),
        "日本語".into(),
        "emoji-😀".into(),
        "s".repeat(v2_identity::SESSION_ID_MAX_BYTES + 1),
    ];
    let invalid_sources = vec![
        String::new(),
        ".leading".into(),
        "-leading".into(),
        "_leading".into(),
        "has space".into(),
        "has\0nul".into(),
        "semi;colon".into(),
        "café".into(),
        "日本語".into(),
        "emoji-😀".into(),
        "s".repeat(v2_identity::SOURCE_ID_MAX_BYTES + 1),
    ];

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin unicode transaction");
    let mut keys: Vec<(SourceKey, SessionKey)> = Vec::new();
    for (source, session) in &valid_pairs {
        assert!(
            store_accepts_pair(source, session),
            "baseline store should accept {source:?} / {session:?}"
        );
        assert!(v2_identity::validate_source_id(source).is_ok());
        assert!(v2_identity::validate_session_id(session).is_ok());
        let source_key =
            v2_identity::intern_source(&transaction, source).expect("intern valid source");
        let session_key = v2_identity::intern_session(&transaction, source_key, session)
            .expect("intern valid session");
        keys.push((source_key, session_key));
    }
    for ((source_key, session_key), (source, session)) in keys.iter().zip(valid_pairs.iter()) {
        assert_eq!(
            &v2_identity::source_id(&transaction, *source_key).unwrap(),
            source
        );
        assert_eq!(
            &v2_identity::session_id(&transaction, *source_key, *session_key).unwrap(),
            session
        );
    }

    let (sample_source, _) = keys[0];
    for value in &invalid_sessions {
        assert!(
            matches!(
                v2_identity::validate_session_id(value),
                Err(IdentityError::InvalidSessionId)
            ),
            "session identifier should be refused: {value:?}"
        );
        assert!(matches!(
            v2_identity::intern_session(&transaction, sample_source, value),
            Err(IdentityError::InvalidSessionId)
        ));
        assert!(
            !store_accepts_pair("harness.unicode", value),
            "baseline store must refuse the same session value: {value:?}"
        );
    }
    for value in &invalid_sources {
        assert!(
            matches!(
                v2_identity::validate_source_id(value),
                Err(IdentityError::InvalidSourceId)
            ),
            "source identifier should be refused: {value:?}"
        );
        assert!(matches!(
            v2_identity::intern_source(&transaction, value),
            Err(IdentityError::InvalidSourceId)
        ));
        assert!(
            !store_accepts_pair(value, "session-1"),
            "baseline store must refuse the same source value: {value:?}"
        );
    }
    assert_eq!(
        count_rows(&transaction, "agenturm_v2_source_keys"),
        valid_pairs.len() as i64
    );
    assert_eq!(
        count_rows(&transaction, "agenturm_v2_session_keys"),
        valid_pairs.len() as i64
    );
    transaction.commit().expect("commit unicode transaction");

    let stored_source: Vec<u8> = connection
        .query_row(
            "SELECT source_id FROM agenturm_v2_source_keys WHERE source_key = ?1",
            [keys[0].0.sql_value()],
            |row| row.get(0),
        )
        .expect("read max-length source blob");
    assert_eq!(stored_source, max_source.as_bytes());
    let stored_session: Vec<u8> = connection
        .query_row(
            "SELECT session_id FROM agenturm_v2_session_keys WHERE session_key = ?1",
            [keys[0].1.sql_value()],
            |row| row.get(0),
        )
        .expect("read max-length session blob");
    assert_eq!(stored_session, max_session.as_bytes());
    assert_eq!(
        v2_identity::source_id(&connection, keys[0].0).unwrap(),
        max_source
    );
    assert_eq!(
        v2_identity::session_id(&connection, keys[0].0, keys[0].1).unwrap(),
        max_session
    );
}

#[test]
fn v2_c02_restart() {
    let scratch = Scratch::new("restart");
    let db = scratch.db();
    let alpha = "harness.alpha";
    let beta = "harness.beta";
    let shared = "shared-session";
    let alpha_only = "alpha-only";
    {
        let mut store = Store::open(&db).expect("open synthetic baseline store");
        let alpha_batch = ObservationBatch {
            request_id: "request-restart-alpha".into(),
            source_id: alpha.into(),
            expected_cursor: None,
            next_cursor: "alpha-cursor-1".into(),
            observations: vec![
                session_observation("event-alpha-1", shared, 1_700_000_000_000_000_001),
                session_observation("event-alpha-2", alpha_only, 1_700_000_000_000_000_002),
                source_observation("event-alpha-gap", 1_700_000_000_000_000_003),
            ],
        };
        let beta_batch = ObservationBatch {
            request_id: "request-restart-beta".into(),
            source_id: beta.into(),
            expected_cursor: None,
            next_cursor: "beta-cursor-1".into(),
            observations: vec![session_observation(
                "event-beta-1",
                shared,
                1_700_000_000_000_000_004,
            )],
        };
        assert!(matches!(
            store.commit_batch(&alpha_batch).unwrap(),
            agenturm_store::CommitOutcome::Committed { inserted: 3 }
        ));
        assert!(matches!(
            store.commit_batch(&beta_batch).unwrap(),
            agenturm_store::CommitOutcome::Committed { inserted: 1 }
        ));
    }

    let mut connection = Connection::open(&db).expect("open dictionary connection");
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .expect("enable foreign keys");
    v2_identity::create_schema(&connection).expect("create identity dictionary schema");
    v2_identity::validate_schema(&connection).expect("validate identity dictionary schema");

    let (source_alpha, source_beta, shared_alpha, shared_beta, alpha_only_key) = {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin initial backfill");
        let first = v2_identity::backfill_from_observations(&transaction, 2)
            .expect("backfill bounded batches");
        assert_eq!(
            first,
            BackfillReport {
                observations: 4,
                sources_inserted: 2,
                sessions_inserted: 3,
                batches: 2,
            }
        );
        let second =
            v2_identity::backfill_from_observations(&transaction, 2).expect("idempotent backfill");
        assert_eq!(second.observations, 4);
        assert_eq!(second.sources_inserted, 0);
        assert_eq!(second.sessions_inserted, 0);
        transaction.commit().expect("commit initial backfill");
        let source_alpha = v2_identity::lookup_source(&connection, alpha)
            .unwrap()
            .expect("alpha key");
        let source_beta = v2_identity::lookup_source(&connection, beta)
            .unwrap()
            .expect("beta key");
        let shared_alpha = v2_identity::lookup_session(&connection, source_alpha, shared)
            .unwrap()
            .expect("alpha shared key");
        let shared_beta = v2_identity::lookup_session(&connection, source_beta, shared)
            .unwrap()
            .expect("beta shared key");
        let alpha_only_key = v2_identity::lookup_session(&connection, source_alpha, alpha_only)
            .unwrap()
            .expect("alpha-only key");
        assert_ne!(source_alpha, source_beta);
        assert_ne!(shared_alpha, shared_beta);
        (
            source_alpha,
            source_beta,
            shared_alpha,
            shared_beta,
            alpha_only_key,
        )
    };

    assert_eq!(
        v2_identity::session_id(&connection, source_alpha, shared_alpha).unwrap(),
        shared
    );
    assert_eq!(
        v2_identity::session_id(&connection, source_beta, shared_beta).unwrap(),
        shared
    );
    assert_eq!(
        v2_identity::session_id(&connection, source_alpha, alpha_only_key).unwrap(),
        alpha_only
    );
    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 2);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 3);
    let first_metadata: IdentityStorageMetadata =
        v2_identity::measure_storage(&connection).expect("measure dictionary before restart");
    assert!(first_metadata.measured_total_bytes > 0);
    drop(connection);

    let mut connection = Connection::open(&db).expect("reopen dictionary database");
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .expect("enable foreign keys on reopen");
    v2_identity::validate_schema(&connection).expect("reopened dictionary schema validates");
    assert_eq!(
        v2_identity::lookup_source(&connection, alpha).unwrap(),
        Some(source_alpha)
    );
    assert_eq!(
        v2_identity::lookup_source(&connection, beta).unwrap(),
        Some(source_beta)
    );
    assert_eq!(
        v2_identity::lookup_session(&connection, source_alpha, shared).unwrap(),
        Some(shared_alpha)
    );
    assert_eq!(
        v2_identity::lookup_session(&connection, source_beta, shared).unwrap(),
        Some(shared_beta)
    );
    assert_eq!(
        v2_identity::source_id(&connection, source_alpha).unwrap(),
        alpha
    );
    assert_eq!(
        v2_identity::source_id(&connection, source_beta).unwrap(),
        beta
    );
    assert_eq!(
        v2_identity::session_id(&connection, source_alpha, shared_alpha).unwrap(),
        shared
    );
    assert_eq!(
        v2_identity::session_id(&connection, source_beta, shared_beta).unwrap(),
        shared
    );
    assert_eq!(
        v2_identity::session_id(&connection, source_alpha, alpha_only_key).unwrap(),
        alpha_only
    );
    assert_eq!(
        v2_identity::optional_session_id(&connection, source_alpha, None).unwrap(),
        None
    );
    let reopened_metadata =
        v2_identity::measure_storage(&connection).expect("measure after reopen");
    assert_eq!(reopened_metadata, first_metadata);

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin reopened backfill");
    let report =
        v2_identity::backfill_from_observations(&transaction, 1024).expect("reopened backfill");
    assert_eq!(report.observations, 4);
    assert_eq!(report.sources_inserted, 0);
    assert_eq!(report.sessions_inserted, 0);
    transaction.commit().expect("commit reopened backfill");
    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 2);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 3);
}

#[test]
fn v2_c02_rollback() {
    let mut connection = memory_db();
    create_observations_table(&connection);

    let stale_source = {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin rolled-back intern transaction");
        let source = v2_identity::intern_source(&transaction, "harness.alpha")
            .expect("intern rolled-back source");
        let session = v2_identity::intern_session(&transaction, source, "rollback-session")
            .expect("intern rolled-back session");
        assert_eq!(
            v2_identity::session_id(&transaction, source, session).unwrap(),
            "rollback-session"
        );
        transaction.rollback().expect("rollback intern transaction");
        source
    };
    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 0);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 0);
    assert_eq!(
        v2_identity::lookup_source(&connection, "harness.alpha").unwrap(),
        None
    );
    assert!(matches!(
        v2_identity::source_id(&connection, stale_source),
        Err(IdentityError::UnknownSourceKey)
    ));

    {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin rolled-back validation transaction");
        let source = v2_identity::intern_source(&transaction, "harness.alpha")
            .expect("intern source before validation failure");
        let _ = v2_identity::intern_session(&transaction, source, "rollback-session")
            .expect("intern session before validation failure");
        assert!(matches!(
            v2_identity::intern_optional_session(&transaction, source, Some("bad session")),
            Err(IdentityError::InvalidSessionId)
        ));
        transaction
            .rollback()
            .expect("rollback failed validation batch");
    }
    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 0);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 0);
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin orphan-key probe");
    assert!(matches!(
        v2_identity::intern_session(&transaction, stale_source, "rollback-session"),
        Err(IdentityError::UnknownSourceKey)
    ));
    transaction.rollback().expect("rollback orphan-key probe");

    // A bounded backfill that fails on a later chunk must leave no earlier
    // dictionary key behind when the admission transaction rolls back.
    connection
        .execute(
            "INSERT INTO agenturm_observations(source_id, event_id, revision, session_id)
             VALUES (?1, ?2, ?3, ?4)",
            params!["harness.rollback", "event-1", 0, "valid-session"],
        )
        .expect("insert valid synthetic observation");
    connection
        .execute(
            "INSERT INTO agenturm_observations(source_id, event_id, revision, session_id)
             VALUES (?1, ?2, ?3, ?4)",
            params!["harness.rollback", "event-2", 0, "invalid session"],
        )
        .expect("insert invalid synthetic observation");
    {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin failing backfill transaction");
        assert!(matches!(
            v2_identity::backfill_from_observations(&transaction, 1),
            Err(IdentityError::InvalidSessionId)
        ));
        transaction.rollback().expect("rollback failed backfill");
    }
    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 0);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 0);
    assert_eq!(
        v2_identity::lookup_source(&connection, "harness.rollback").unwrap(),
        None
    );

    // Positive control: after repairing the bad row a single transaction
    // commits both identities and a later rolled-back batch leaves them intact.
    connection
        .execute(
            "UPDATE agenturm_observations SET session_id = ?1
             WHERE source_id = ?2 AND event_id = ?3",
            params!["valid-session", "harness.rollback", "event-2"],
        )
        .expect("repair synthetic observation");
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin repaired backfill transaction");
    let report = v2_identity::backfill_from_observations(&transaction, 1)
        .expect("repaired backfill succeeds");
    assert_eq!(report.observations, 2);
    assert_eq!(report.sources_inserted, 1);
    assert_eq!(report.sessions_inserted, 1);
    assert_eq!(report.batches, 2);
    transaction.commit().expect("commit repaired backfill");
    let source = v2_identity::lookup_source(&connection, "harness.rollback")
        .unwrap()
        .expect("committed source key");
    let session = v2_identity::lookup_session(&connection, source, "valid-session")
        .unwrap()
        .expect("committed session key");
    assert_eq!(
        v2_identity::session_id(&connection, source, session).unwrap(),
        "valid-session"
    );

    {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin later rollback transaction");
        let extra_source =
            v2_identity::intern_source(&transaction, "harness.extra").expect("intern extra source");
        let _ = v2_identity::intern_session(&transaction, extra_source, "extra-session")
            .expect("intern extra session");
        transaction.rollback().expect("rollback later batch");
    }
    assert_eq!(count_rows(&connection, "agenturm_v2_source_keys"), 1);
    assert_eq!(count_rows(&connection, "agenturm_v2_session_keys"), 1);
    assert_eq!(
        v2_identity::lookup_source(&connection, "harness.extra").unwrap(),
        None
    );
}

#[test]
fn v2_c02_metadata() {
    let mut connection = memory_db();
    let empty = v2_identity::measure_storage(&connection).expect("measure empty dictionary");
    assert_eq!(empty.source_rows, 0);
    assert_eq!(empty.session_rows, 0);
    assert_eq!(empty.source_identity_bytes, 0);
    assert_eq!(empty.session_identity_bytes, 0);
    assert_eq!(
        empty.measured_total_bytes,
        empty.source_table_bytes
            + empty.source_index_bytes
            + empty.session_table_bytes
            + empty.session_index_bytes
    );

    let source = format!("source.{}", "a".repeat(80));
    let session = format!("session.{}", "b".repeat(400));
    let (source_key, session_key) = {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin metadata transaction");
        let source_key =
            v2_identity::intern_source(&transaction, &source).expect("intern measured source");
        let session_key = v2_identity::intern_session(&transaction, source_key, &session)
            .expect("intern measured session");
        transaction.commit().expect("commit metadata transaction");
        (source_key, session_key)
    };
    assert_eq!(
        v2_identity::session_id(&connection, source_key, session_key).unwrap(),
        session
    );

    let metadata = v2_identity::measure_storage(&connection).expect("measure populated dictionary");
    assert_eq!(metadata.source_rows, 1);
    assert_eq!(metadata.session_rows, 1);
    assert_eq!(metadata.source_identity_bytes, source.len() as u64);
    assert_eq!(metadata.session_identity_bytes, session.len() as u64);
    assert_eq!(
        metadata.measured_total_bytes,
        metadata.source_table_bytes
            + metadata.source_index_bytes
            + metadata.session_table_bytes
            + metadata.session_index_bytes
    );
    assert!(metadata.source_table_bytes > 0);
    assert!(metadata.source_index_bytes > 0);
    assert!(metadata.session_table_bytes > 0);
    assert!(metadata.session_index_bytes > 0);
    assert!(
        metadata.measured_total_bytes
            >= metadata.source_identity_bytes + metadata.session_identity_bytes,
        "measured dictionary bytes must account for stored identity payloads"
    );

    let direct_dbstat: i64 = connection
        .query_row(
            "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat
             WHERE name IN (?1, ?2, ?3, ?4)",
            params![
                v2_identity::SOURCE_KEY_TABLE,
                v2_identity::SOURCE_KEY_INDEX,
                v2_identity::SESSION_KEY_TABLE,
                v2_identity::SESSION_KEY_INDEX
            ],
            |row| row.get(0),
        )
        .expect("direct dbstat dictionary measurement");
    assert_eq!(metadata.measured_total_bytes, direct_dbstat as u64);

    let page_bytes: i64 = connection
        .query_row(
            "SELECT (SELECT page_count FROM pragma_page_count())
                  * (SELECT page_size FROM pragma_page_size())",
            [],
            |row| row.get(0),
        )
        .expect("read SQLite page bytes");
    assert!(
        metadata.measured_total_bytes <= page_bytes as u64,
        "dictionary bytes are a subset of SQLite allocated page bytes"
    );

    // Positive control: adding more long identities grows the measured
    // dictionary pages; measurement includes the dictionary tables and indexes
    // rather than assuming metadata is free. Small additions can stay inside
    // the existing SQLite leaf pages, so add a bounded batch that must spill.
    let mut expected_rows = 1u64;
    let mut expected_source_bytes = metadata.source_identity_bytes;
    let mut expected_session_bytes = metadata.session_identity_bytes;
    let mut grown = metadata;
    for index in 0..24 {
        let next_source = format!("source.{index:02}.{}", "c".repeat(70));
        let next_session = format!("session.{index:02}.{}", "d".repeat(400));
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin growth transaction");
        let source_key =
            v2_identity::intern_source(&transaction, &next_source).expect("intern growth source");
        let _ = v2_identity::intern_session(&transaction, source_key, &next_session)
            .expect("intern growth session");
        transaction.commit().expect("commit growth transaction");
        expected_rows += 1;
        expected_source_bytes += next_source.len() as u64;
        expected_session_bytes += next_session.len() as u64;
        grown = v2_identity::measure_storage(&connection).expect("measure grown dictionary");
        if grown.measured_total_bytes > metadata.measured_total_bytes {
            break;
        }
    }
    assert_eq!(grown.source_rows, expected_rows);
    assert_eq!(grown.session_rows, expected_rows);
    assert_eq!(grown.source_identity_bytes, expected_source_bytes);
    assert_eq!(grown.session_identity_bytes, expected_session_bytes);
    assert!(
        grown.measured_total_bytes > metadata.measured_total_bytes,
        "measured dictionary bytes must include added identities: {} -> {}",
        metadata.measured_total_bytes,
        grown.measured_total_bytes
    );
}

#[test]
fn v2_c02_schema() {
    let second = Connection::open_in_memory().expect("open second synthetic memory db");
    assert!(matches!(v2_identity::create_schema(&second), Ok(())));
    assert!(
        v2_identity::create_schema(&second).is_err(),
        "duplicate schema install must fail"
    );
    v2_identity::validate_schema(&second).expect("fresh schema validates");

    let tampered = Connection::open_in_memory().expect("open tampered synthetic db");
    v2_identity::create_schema(&tampered).expect("create tampered schema baseline");
    tampered
        .execute_batch(
            "DROP INDEX agenturm_v2_session_keys_by_identity;
             CREATE UNIQUE INDEX agenturm_v2_session_keys_by_identity
                 ON agenturm_v2_session_keys(session_id, source_key);",
        )
        .expect("tamper session identity index");
    assert!(matches!(
        v2_identity::validate_schema(&tampered),
        Err(IdentityError::InvalidSchema)
    ));

    let constraints = memory_db();
    assert!(
        constraints
            .execute(
                "INSERT INTO agenturm_v2_source_keys(source_id) VALUES (?1)",
                params![b"".as_slice()],
            )
            .is_err()
    );
    assert!(
        constraints
            .execute(
                "INSERT INTO agenturm_v2_source_keys(source_id) VALUES (?1)",
                params![b"has\0nul".as_slice()],
            )
            .is_err()
    );
    let too_long_source = vec![b'a'; v2_identity::SOURCE_ID_MAX_BYTES + 1];
    assert!(
        constraints
            .execute(
                "INSERT INTO agenturm_v2_source_keys(source_id) VALUES (?1)",
                params![too_long_source.as_slice()],
            )
            .is_err()
    );
    assert!(
        constraints
            .execute(
                "INSERT INTO agenturm_v2_source_keys(source_id) VALUES (NULL)",
                [],
            )
            .is_err()
    );

    let mut connection = memory_db();
    let source_key = {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin constraint transaction");
        let source_key =
            v2_identity::intern_source(&transaction, "harness.constraints").expect("intern source");
        transaction.commit().expect("commit constraint source");
        source_key
    };
    assert!(
        connection
            .execute(
                "INSERT INTO agenturm_v2_session_keys(source_key, session_id) VALUES (?1, ?2)",
                params![source_key.sql_value(), b"".as_slice()],
            )
            .is_err()
    );
    assert!(
        connection
            .execute(
                "INSERT INTO agenturm_v2_session_keys(source_key, session_id) VALUES (?1, ?2)",
                params![source_key.sql_value(), b"has\0nul".as_slice()],
            )
            .is_err()
    );
    let too_long_session = vec![b'a'; v2_identity::SESSION_ID_MAX_BYTES + 1];
    assert!(
        connection
            .execute(
                "INSERT INTO agenturm_v2_session_keys(source_key, session_id) VALUES (?1, ?2)",
                params![source_key.sql_value(), too_long_session.as_slice()],
            )
            .is_err()
    );
    assert!(
        connection
            .execute(
                "INSERT INTO agenturm_v2_session_keys(source_key, session_id) VALUES (?1, NULL)",
                params![source_key.sql_value()],
            )
            .is_err()
    );

    // Tampered dictionary bytes that bypass admission validation fail closed
    // when reverse-mapped rather than being returned as identifiers.
    let corrupt_key = {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin corrupt identity transaction");
        let key = v2_identity::intern_source(&transaction, "harness.corrupt")
            .expect("intern source before corruption");
        transaction
            .commit()
            .expect("commit corrupt identity transaction");
        key
    };
    connection
        .execute(
            "UPDATE agenturm_v2_source_keys SET source_id = ?1 WHERE source_key = ?2",
            params![b"has space".as_slice(), corrupt_key.sql_value()],
        )
        .expect("corrupt synthetic source blob");
    assert!(matches!(
        v2_identity::source_id(&connection, corrupt_key),
        Err(IdentityError::CorruptStoredIdentity)
    ));
    connection
        .execute(
            "UPDATE agenturm_v2_source_keys SET source_id = ?1 WHERE source_key = ?2",
            params![&[0xff_u8][..], corrupt_key.sql_value()],
        )
        .expect("corrupt synthetic source utf8");
    assert!(matches!(
        v2_identity::source_id(&connection, corrupt_key),
        Err(IdentityError::CorruptStoredIdentity)
    ));

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin invalid batch rows transaction");
    assert!(matches!(
        v2_identity::backfill_from_observations(&transaction, 0),
        Err(IdentityError::InvalidBackfillRows)
    ));
    assert!(matches!(
        v2_identity::backfill_from_observations(
            &transaction,
            v2_identity::MAX_BACKFILL_BATCH_ROWS + 1
        ),
        Err(IdentityError::InvalidBackfillRows)
    ));
    transaction
        .rollback()
        .expect("rollback invalid batch rows probe");
}
