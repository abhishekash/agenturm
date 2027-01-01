//! Contract, parity, adversarial and bounded-work tests for C08 compact
//! roster/lifecycle and attention readers. Synthetic temporary fixtures only.

use super::{
    query_roster_sessions, query_sessions, query_sessions_from_sources,
    recompute_session_summaries, session_roster_preview,
};
use crate::native_attention::NativeAttentionQuery;
use crate::v2_admission;
use crate::v2_attention::{
    affected_request_sessions, contains_native_attention_event, query_native_attention,
    query_pending_requests, rebuild_request_projection,
};
use crate::v2_indexes;
use crate::v2_kind;
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CommitOutcome, ObservationBatch, ObservationIdentity, ObservationKind as StoredKind, Result,
    SessionKey, SessionPosition, SessionQuery, Store, StoreError, StoredObservation, StoredScope,
};
use agenturm_kernel::native_attention::{NativeAttentionKind, NativeAttentionScope};
use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use agenturm_kernel::permission::{
    PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
};
use agenturm_kernel::{ExtensionId, ReadSnapshot, RelationshipKind, WorkerLaunch, WorkerSpawn};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const SOURCE_A: &str = "fixture.c08-a";
const SOURCE_B: &str = "fixture.c08-b";
const SOURCE_C: &str = "fixture.c08-c";
const COLLECTOR: &str = "otlp.c08-attention";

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
        let base = Path::new("/tmp/opencode/agenturm-v2-c08-tests");
        fs::create_dir_all(base).expect("create synthetic temporary root");
        let root = base.join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir(&root).expect("create isolated synthetic scratch");
        Self { root }
    }

    fn v1_db(&self) -> PathBuf {
        self.root.join("v1.sqlite")
    }

    fn compact_db(&self) -> PathBuf {
        self.root.join("compact.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn open_compact(db: &Path) -> Connection {
    let connection = Connection::open(db).expect("open synthetic compact database");
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .expect("enable WAL fixture journal");
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .expect("configure fixture sync");
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .expect("enable fixture foreign keys");
    v2_admission::create_schema(&connection).expect("create real C05 compact schema");
    v2_admission::validate_schema(&connection).expect("validate real C05 compact schema");
    v2_indexes::install_indexes(&connection).expect("install real C06 compact indexes");
    v2_indexes::validate_indexes(&connection).expect("validate real C06 compact indexes");
    v2_admission::validate_schema(&connection).expect("C05 schema validates with C06 indexes");
    crate::initialize_history_identity(&connection).expect("initialize compact history identity");
    connection
}

struct PairFixture {
    v1: Store,
    compact: Connection,
    next_request: u64,
    cursors: BTreeMap<String, String>,
    _scratch: Scratch,
}

impl PairFixture {
    fn open(label: &str) -> Self {
        let scratch = Scratch::new(label);
        let v1 = Store::open(scratch.v1_db()).expect("open v1 oracle store");
        let compact = open_compact(&scratch.compact_db());
        Self {
            v1,
            compact,
            next_request: 0,
            cursors: BTreeMap::new(),
            _scratch: scratch,
        }
    }

    fn commit_source(
        &mut self,
        source: &str,
        observations: Vec<StoredObservation>,
    ) -> (i64, usize) {
        self.next_request += 1;
        let sequence = self.next_request;
        let expected_cursor = self.cursors.get(source).cloned();
        let next_cursor = format!("c08-cursor-{sequence}");
        let batch = ObservationBatch {
            request_id: format!("c08-request-{sequence}"),
            source_id: source.to_owned(),
            expected_cursor,
            next_cursor: next_cursor.clone(),
            observations,
        };
        let v1_outcome = self
            .v1
            .commit_batch(&batch)
            .expect("v1 oracle commits valid batch");
        let compact_outcome = v2_admission::admit_compact_batch(&mut self.compact, &batch)
            .expect("compact admission commits valid batch");
        self.cursors.insert(source.to_owned(), next_cursor);
        match (v1_outcome, compact_outcome) {
            (
                CommitOutcome::Committed {
                    inserted: v1_inserted,
                },
                AdmissionOutcome::Committed {
                    sequence,
                    inserted: compact_inserted,
                },
            ) => {
                assert_eq!(v1_inserted, compact_inserted, "admission parity");
                (sequence.get(), compact_inserted)
            }
            (CommitOutcome::Replay, AdmissionOutcome::Replay { sequence }) => (sequence.get(), 0),
            (left, right) => panic!("commit outcome mismatch: {left:?} vs {right:?}"),
        }
    }

    fn commit_compact_only(&mut self, source: &str, observations: Vec<StoredObservation>) -> i64 {
        self.next_request += 1;
        let sequence = self.next_request;
        let expected_cursor = self.cursors.get(source).cloned();
        let next_cursor = format!("c08-cursor-{sequence}");
        let batch = ObservationBatch {
            request_id: format!("c08-compact-only-{sequence}"),
            source_id: source.to_owned(),
            expected_cursor,
            next_cursor: next_cursor.clone(),
            observations,
        };
        let outcome = v2_admission::admit_compact_batch(&mut self.compact, &batch)
            .expect("compact-only synthetic admission succeeds");
        self.cursors.insert(source.to_owned(), next_cursor);
        match outcome {
            AdmissionOutcome::Committed { sequence, .. } => sequence.get(),
            AdmissionOutcome::Replay { sequence } => sequence.get(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stored_row(
    event_id: &str,
    revision: u32,
    session: Option<&str>,
    worker: Option<&str>,
    turn: Option<&str>,
    operation: Option<&str>,
    observed_at: u64,
    kind: StoredKind,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: if session.is_some() {
                StoredScope::Session
            } else {
                StoredScope::Source
            },
            session_id: session.map(str::to_owned),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
            operation_id: operation.map(str::to_owned),
        },
        observed_at_unix_ns: observed_at,
        kind,
    }
}

fn activity(event_id: &str, session: &str, at: u64) -> StoredObservation {
    stored_row(
        event_id,
        0,
        Some(session),
        None,
        None,
        None,
        at,
        StoredKind::Activity {
            category: "work".into(),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn lifecycle(
    event_id: &str,
    revision: u32,
    session: &str,
    worker: Option<&str>,
    turn: Option<&str>,
    at: u64,
    state: &str,
    reason_code: Option<&str>,
) -> StoredObservation {
    stored_row(
        event_id,
        revision,
        Some(session),
        worker,
        turn,
        None,
        at,
        StoredKind::Lifecycle {
            state: state.into(),
            reason_code: reason_code.map(str::to_owned),
        },
    )
}

fn relationship(
    event_id: &str,
    session: &str,
    at: u64,
    parent: &str,
    kind: RelationshipKind,
) -> StoredObservation {
    stored_row(
        event_id,
        0,
        Some(session),
        None,
        None,
        None,
        at,
        StoredKind::Relationship {
            relationship_kind: kind,
            parent_session_id: parent.into(),
        },
    )
}

fn source_gap(event_id: &str, at: u64) -> StoredObservation {
    stored_row(
        event_id,
        0,
        None,
        None,
        None,
        None,
        at,
        StoredKind::Diagnostic {
            code: "possible_source_gap".into(),
            severity: "warning".into(),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn native_request(
    event_id: &str,
    revision: u32,
    session: &str,
    worker: Option<&str>,
    turn: Option<&str>,
    at: u64,
    request_id: &str,
    kind: NativeRequestKind,
    state: NativeRequestState,
) -> StoredObservation {
    stored_row(
        event_id,
        revision,
        Some(session),
        worker,
        turn,
        None,
        at,
        StoredKind::NativeRequest(NativeRequest {
            request_id: request_id.into(),
            request_kind: kind,
            state,
        }),
    )
}

fn permission_decision(
    event_id: &str,
    session: &str,
    worker: Option<&str>,
    turn: Option<&str>,
    at: u64,
    request_id: Option<&str>,
    decision: PermissionDecisionKind,
) -> StoredObservation {
    stored_row(
        event_id,
        0,
        Some(session),
        worker,
        turn,
        None,
        at,
        StoredKind::PermissionDecision(PermissionDecision {
            request_id: request_id.map(str::to_owned),
            decision,
            capability: "shell".into(),
            target: "command".into(),
            scope: PermissionScope::Session,
            origin: PermissionOrigin::User,
        }),
    )
}

fn error_text<T>(result: Result<T>) -> String {
    match result {
        Ok(_) => panic!("expected an error result"),
        Err(error) => error.to_string(),
    }
}

fn error_kind<T>(result: Result<T>) -> &'static str {
    match result {
        Ok(_) => panic!("expected an error result"),
        Err(StoreError::Invalid(_)) => "invalid",
        Err(StoreError::ExpiredHistorySnapshot { .. }) => "expired",
        Err(StoreError::SnapshotReplaced) => "replaced",
        Err(StoreError::Sqlite(_)) => "sqlite",
        Err(StoreError::Serialization(_)) => "serialization",
        Err(_) => "other",
    }
}

fn rebuild_request_projection_in_writer(
    connection: &Connection,
    keys: &[(String, String)],
    sequence: i64,
) -> Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE")?;
    match rebuild_request_projection(connection, keys, sequence) {
        Ok(()) => {
            connection.execute_batch("COMMIT")?;
            Ok(())
        }
        Err(error) => {
            connection.execute_batch("ROLLBACK")?;
            Err(error)
        }
    }
}

fn walk_sessions_compare(
    fixture: &PairFixture,
    mut query: SessionQuery,
    use_roster: bool,
    allowed: Option<&BTreeSet<ExtensionId>>,
) {
    for page_index in 0..10_000usize {
        let left = if use_roster {
            fixture
                .v1
                .query_roster_sessions(&query)
                .unwrap_or_else(|error| panic!("v1 roster page {page_index}: {error}"))
        } else {
            match allowed {
                Some(allowed) => fixture.v1.query_sessions_from_sources(&query, allowed),
                None => fixture.v1.query_sessions(&query),
            }
            .unwrap_or_else(|error| panic!("v1 session page {page_index}: {error}"))
        };
        let right = if use_roster {
            query_roster_sessions(&fixture.compact, &query)
        } else {
            match allowed {
                Some(allowed) => query_sessions_from_sources(&fixture.compact, &query, allowed),
                None => query_sessions(&fixture.compact, &query),
            }
        }
        .unwrap_or_else(|error| panic!("compact session page {page_index}: {error}"));
        assert_eq!(right, left, "session parity failed on page {page_index}");
        let Some(next) = right.next_before else {
            return;
        };
        query.before = Some(next);
        query.snapshot_id = Some(right.snapshot_id);
    }
    panic!("session pagination exceeded safety bound");
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RequestPageView {
    pending: Vec<crate::request_index_page::RequestPageRow>,
    snapshot_id: ReadSnapshot,
    partial: bool,
    has_next: bool,
}

fn request_page_view(page: &crate::request_index_page::RequestPage) -> RequestPageView {
    RequestPageView {
        pending: page.pending.clone(),
        snapshot_id: page.snapshot_id,
        partial: page.partial,
        has_next: page.next.is_some(),
    }
}

fn request_page_compact_view(
    page: &Option<crate::request_index_page::RequestPage>,
) -> Option<RequestPageView> {
    page.as_ref().map(request_page_view)
}

fn walk_requests_compare(
    fixture: &PairFixture,
    mut query: crate::request_index_page::RequestQuery,
    allowed: Option<&BTreeSet<ExtensionId>>,
) {
    let mut left_query = query.clone();
    for page_index in 0..10_000usize {
        let left = fixture
            .v1
            .query_pending_requests(&left_query, allowed)
            .unwrap_or_else(|error| panic!("v1 request page {page_index}: {error}"));
        let right = query_pending_requests(&fixture.compact, &query, allowed)
            .unwrap_or_else(|error| panic!("compact request page {page_index}: {error}"));
        assert_eq!(
            request_page_compact_view(&right),
            left.as_ref().map(request_page_view),
            "request parity failed on page {page_index}"
        );
        let (Some(left_page), Some(right_page)) = (left, right) else {
            return;
        };
        let (Some(left_next), Some(right_next)) = (left_page.next, right_page.next) else {
            return;
        };
        left_query.after = Some(left_next);
        left_query.snapshot_id = Some(left_page.snapshot_id);
        query.after = Some(right_next);
        query.snapshot_id = Some(right_page.snapshot_id);
    }
    panic!("request pagination exceeded safety bound");
}

fn request_query(
    source: Option<&str>,
    session: Option<&str>,
    snapshot_id: Option<ReadSnapshot>,
    limit: usize,
) -> crate::request_index_page::RequestQuery {
    crate::request_index_page::RequestQuery {
        source_id: source.map(|value| ExtensionId::parse(value).unwrap()),
        session_id: session.map(str::to_owned),
        snapshot_id,
        after: None,
        limit,
    }
}

fn native_query(
    source: Option<&str>,
    session: Option<&str>,
    snapshot_id: Option<ReadSnapshot>,
    limit: usize,
) -> NativeAttentionQuery {
    NativeAttentionQuery {
        source_id: source.map(|value| ExtensionId::parse(value).unwrap()),
        session_id: session.map(str::to_owned),
        snapshot_id,
        limit,
        include_receiver_clock: false,
    }
}

fn compact_head(connection: &Connection) -> i64 {
    v2_admission::resolve_compact_snapshot(connection, None)
        .expect("resolve compact head")
        .1
}

type RequestIndexRow = (
    String,
    String,
    u32,
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
    String,
    String,
);

fn request_index_rows(
    connection: &Connection,
    source: &str,
    session: &str,
) -> Vec<RequestIndexRow> {
    connection
        .prepare(
            "SELECT event_id, session_id, revision, valid_from, valid_until,
                    turn_id, worker_id, kind, reason
             FROM agenturm_request_index
             WHERE source_id = ?1 AND session_id = ?2
             ORDER BY event_id, valid_from",
        )
        .unwrap()
        .query_map(params![source, session], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

#[test]
fn v2_c08_late() {
    let mut fixture = PairFixture::open("late");
    fixture.commit_source(
        SOURCE_A,
        vec![
            lifecycle(
                "lifecycle-move",
                0,
                "alpha",
                None,
                Some("turn-a"),
                100,
                "failed",
                Some("boom"),
            ),
            native_request(
                "pending-move",
                0,
                "alpha",
                None,
                Some("turn-a"),
                110,
                &"8".repeat(64),
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
            activity("alpha-activity", "alpha", 140),
            lifecycle(
                "stable-life",
                0,
                "gamma",
                None,
                Some("turn-g"),
                120,
                "completed",
                None,
            ),
            lifecycle(
                "stable-request",
                0,
                "gamma",
                None,
                Some("turn-g"),
                130,
                "paused",
                Some("codex_approval_request"),
            ),
            activity("gamma-activity", "gamma", 150),
        ],
    );
    let before = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    let before_v1 = fixture
        .v1
        .query_sessions(&SessionQuery::latest(10))
        .unwrap();
    assert_eq!(before, before_v1);
    let old_snapshot = before.snapshot_id;
    let gamma_index_before = request_index_rows(&fixture.compact, SOURCE_A, "gamma");
    assert!(!gamma_index_before.is_empty());

    fixture.commit_source(
        SOURCE_A,
        vec![
            lifecycle(
                "lifecycle-move",
                1,
                "beta",
                None,
                Some("turn-b"),
                90,
                "completed",
                None,
            ),
            native_request(
                "pending-move",
                1,
                "beta",
                None,
                Some("turn-b"),
                95,
                &"8".repeat(64),
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
        ],
    );

    let after = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        after,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    let alpha = after
        .sessions
        .iter()
        .find(|session| session.session_id == "alpha")
        .unwrap();
    assert!(alpha.lifecycle.is_none());
    let beta = after
        .sessions
        .iter()
        .find(|session| session.session_id == "beta")
        .unwrap();
    let beta_life = beta.lifecycle.as_ref().unwrap();
    assert_eq!(beta_life.state, "completed");
    assert_eq!(beta_life.turn_id.as_deref(), Some("turn-b"));
    let gamma_before = before
        .sessions
        .iter()
        .find(|session| session.session_id == "gamma")
        .unwrap();
    let gamma_after = after
        .sessions
        .iter()
        .find(|session| session.session_id == "gamma")
        .unwrap();
    assert_eq!(gamma_after, gamma_before);
    assert_eq!(
        request_index_rows(&fixture.compact, SOURCE_A, "gamma"),
        gamma_index_before,
        "correction must not rewrite unrelated request projections"
    );

    let affected = affected_request_sessions(
        &fixture.compact,
        SOURCE_A,
        &["lifecycle-move", "pending-move"],
    )
    .unwrap();
    assert_eq!(
        affected,
        vec![
            (SOURCE_A.to_owned(), "alpha".to_owned()),
            (SOURCE_A.to_owned(), "beta".to_owned()),
        ]
    );
    assert!(!affected.iter().any(|(_, session)| session == "gamma"));

    let pending_latest = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_A), None, None, 10),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        pending_latest,
        fixture
            .v1
            .query_pending_requests(&request_query(Some(SOURCE_A), None, None, 10), None)
            .unwrap()
            .unwrap()
    );
    assert!(
        pending_latest
            .pending
            .iter()
            .any(|row| { row.owner.session_id == "beta" && row.event_id == "pending-move" })
    );
    assert!(
        !pending_latest
            .pending
            .iter()
            .any(|row| row.owner.session_id == "alpha" && row.event_id == "pending-move")
    );

    // The pinned pre-correction snapshot remains immutable and matches V1.
    let pinned = SessionQuery {
        snapshot_id: Some(old_snapshot),
        ..SessionQuery::latest(10)
    };
    let old = query_sessions(&fixture.compact, &pinned).unwrap();
    assert_eq!(old, fixture.v1.query_sessions(&pinned).unwrap());
    assert_eq!(
        old.sessions
            .iter()
            .find(|session| session.session_id == "alpha")
            .unwrap()
            .lifecycle
            .as_ref()
            .unwrap()
            .state,
        "failed"
    );

    // Rebuilding only the explicitly affected request keys is idempotent.
    let before_rebuild = (
        request_index_rows(&fixture.compact, SOURCE_A, "alpha"),
        request_index_rows(&fixture.compact, SOURCE_A, "beta"),
        request_index_rows(&fixture.compact, SOURCE_A, "gamma"),
    );
    let head = compact_head(&fixture.compact);
    rebuild_request_projection_in_writer(
        &fixture.compact,
        &[
            (SOURCE_A.to_owned(), "alpha".to_owned()),
            (SOURCE_A.to_owned(), "beta".to_owned()),
            (SOURCE_A.to_owned(), "gamma".to_owned()),
        ],
        head,
    )
    .unwrap();
    assert_eq!(
        (
            request_index_rows(&fixture.compact, SOURCE_A, "alpha"),
            request_index_rows(&fixture.compact, SOURCE_A, "beta"),
            request_index_rows(&fixture.compact, SOURCE_A, "gamma"),
        ),
        before_rebuild
    );
}

#[test]
fn v2_c08_active() {
    let mut fixture = PairFixture::open("active");
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("session-activity", "session-active", 10),
            lifecycle(
                "turn-one-failed",
                0,
                "session-active",
                None,
                Some("turn-one"),
                200,
                "failed",
                Some("codex_task_failed"),
            ),
        ],
    );
    let old = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        old,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    assert_eq!(
        old.sessions[0]
            .lifecycle
            .as_ref()
            .unwrap()
            .turn_id
            .as_deref(),
        Some("turn-one")
    );

    fixture.commit_source(
        SOURCE_A,
        vec![lifecycle(
            "turn-two-running",
            0,
            "session-active",
            None,
            Some("turn-two"),
            100,
            "running",
            None,
        )],
    );
    let current = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        current,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    let active = current.sessions[0].lifecycle.as_ref().unwrap();
    assert_eq!(active.state, "running");
    assert_eq!(active.turn_id.as_deref(), Some("turn-two"));
    assert_eq!(active.observed_at_unix_ns, 100);
    assert!(current.sessions[0].worker_lifecycles.is_empty());

    let pinned = SessionQuery {
        snapshot_id: Some(old.snapshot_id),
        ..SessionQuery::latest(10)
    };
    let historical = query_sessions(&fixture.compact, &pinned).unwrap();
    assert_eq!(historical, fixture.v1.query_sessions(&pinned).unwrap());
    assert_eq!(
        historical.sessions[0].lifecycle.as_ref().unwrap().state,
        "failed"
    );
}

#[test]
fn v2_c08_missing() {
    let mut fixture = PairFixture::open("missing");
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("no-life-activity", "no-life", 10),
            stored_row(
                "tool-only",
                0,
                Some("no-life"),
                None,
                Some("turn-tool"),
                Some("op-tool"),
                20,
                StoredKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                    operation: None,
                },
            ),
            lifecycle(
                "old-running",
                0,
                "gap-session",
                None,
                Some("turn-old"),
                30,
                "running",
                None,
            ),
            lifecycle(
                "old-failed",
                0,
                "old-failed-session",
                None,
                None,
                25,
                "failed",
                Some("boom"),
            ),
        ],
    );
    let initial = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        initial,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    let no_life = initial
        .sessions
        .iter()
        .find(|session| session.session_id == "no-life")
        .unwrap();
    assert!(no_life.lifecycle.is_none());
    assert!(no_life.worker_lifecycles.is_empty());
    assert!(no_life.parent_session_id.is_none());
    assert!(no_life.relationship_kind.is_none());

    fixture.commit_source(SOURCE_A, vec![source_gap("gap-row", 40)]);
    let gapped = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        gapped,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    for session in &gapped.sessions {
        assert!(
            session.lifecycle.is_none(),
            "missing/unknown lifecycle must stay unknown: {}",
            session.session_id
        );
    }
    let roster = query_roster_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(roster, gapped);
    assert!(!roster.lifecycle_coverage_partial);

    // New generation lifecycle after the gap is admitted and recovered.
    fixture.commit_source(
        SOURCE_A,
        vec![lifecycle(
            "new-generation",
            0,
            "gap-session",
            None,
            Some("turn-new"),
            5,
            "completed",
            None,
        )],
    );
    let recovered = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        recovered,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    assert_eq!(
        recovered
            .sessions
            .iter()
            .find(|session| session.session_id == "gap-session")
            .unwrap()
            .lifecycle
            .as_ref()
            .unwrap()
            .state,
        "completed"
    );
    assert!(
        recovered
            .sessions
            .iter()
            .find(|session| session.session_id == "no-life")
            .unwrap()
            .lifecycle
            .is_none()
    );

    // Preview intentionally carries identities and review versions without facts.
    let preview = session_roster_preview(&fixture.compact, 10).unwrap();
    assert_eq!(preview, fixture.v1.session_roster_preview(10).unwrap());
    assert!(
        preview
            .sessions
            .iter()
            .all(|session| session.lifecycle.is_none()
                && session.worker_lifecycles.is_empty()
                && session.parent_session_id.is_none())
    );
}

#[test]
fn v2_c08_worker() {
    let mut fixture = PairFixture::open("worker");
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("parent-activity", "shared", 10),
            lifecycle(
                "parent-running",
                0,
                "shared",
                None,
                Some("turn-parent"),
                20,
                "running",
                None,
            ),
            lifecycle(
                "worker-one-failed",
                0,
                "shared",
                Some("worker-claude"),
                Some("turn-one"),
                30,
                "failed",
                Some("claude_error"),
            ),
            lifecycle(
                "worker-two-failed",
                0,
                "shared",
                Some("worker-claude"),
                Some("turn-two"),
                30,
                "failed",
                Some("claude_error"),
            ),
            lifecycle(
                "worker-codex-running",
                0,
                "shared",
                Some("worker-codex"),
                Some("turn-one"),
                40,
                "running",
                None,
            ),
            relationship(
                "delegated",
                "shared",
                50,
                "parent-session",
                RelationshipKind::Delegated,
            ),
            stored_row(
                "spawn",
                0,
                Some("shared"),
                Some("worker-codex"),
                Some("turn-one"),
                Some("op-spawn"),
                60,
                StoredKind::WorkerSpawn(WorkerSpawn {
                    child_worker_id: "child-worker".into(),
                }),
            ),
            stored_row(
                "launch",
                0,
                Some("shared"),
                Some("worker-codex"),
                Some("turn-one"),
                Some("op-launch"),
                61,
                StoredKind::WorkerLaunch(WorkerLaunch {
                    child_worker_id: "launch-worker".into(),
                }),
            ),
        ],
    );
    let page = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        page,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    let shared = &page.sessions[0];
    let parent = shared.lifecycle.as_ref().unwrap();
    assert_eq!(parent.state, "running");
    assert!(parent.worker_id.is_none());
    assert_eq!(shared.worker_lifecycles.len(), 3);
    assert!(!shared.worker_lifecycles_truncated);
    assert_eq!(
        shared.worker_lifecycles[0].worker_id.as_deref(),
        Some("worker-claude")
    );
    assert_eq!(
        shared.worker_lifecycles[0].turn_id.as_deref(),
        Some("turn-one")
    );
    assert_eq!(shared.worker_lifecycles[0].state, "failed");
    assert_eq!(
        shared.worker_lifecycles[0].reason_code.as_deref(),
        Some("claude_error")
    );
    assert_eq!(
        shared.worker_lifecycles[1].worker_id.as_deref(),
        Some("worker-claude")
    );
    assert_eq!(
        shared.worker_lifecycles[1].turn_id.as_deref(),
        Some("turn-two")
    );
    assert_eq!(
        shared.worker_lifecycles[2].worker_id.as_deref(),
        Some("worker-codex")
    );
    assert_eq!(shared.worker_lifecycles[2].state, "running");
    assert_eq!(shared.parent_session_id.as_deref(), Some("parent-session"));
    assert_eq!(shared.relationship_kind, Some(RelationshipKind::Delegated));

    // Worker truncation is bounded at 64 ordered anchors with explicit flag.
    let many: Vec<_> = (0..65usize)
        .map(|index| {
            lifecycle(
                &format!("many-worker-{index:02}"),
                0,
                "many",
                Some(&format!("worker-{index:02}")),
                Some(&format!("turn-{index:02}")),
                100 + index as u64,
                "completed",
                None,
            )
        })
        .collect();
    fixture.commit_source(SOURCE_A, many);
    let page = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        page,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    let many_session = page
        .sessions
        .iter()
        .find(|session| session.session_id == "many")
        .unwrap();
    assert_eq!(many_session.worker_lifecycles.len(), 64);
    assert!(many_session.worker_lifecycles_truncated);
}

#[test]
fn v2_c08_relationship_survives_source_gap() {
    let mut fixture = PairFixture::open("relationship-gap");
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("relationship-gap-activity", "relationship-gap-session", 10),
            lifecycle(
                "relationship-gap-life",
                0,
                "relationship-gap-session",
                None,
                Some("turn-before-gap"),
                20,
                "running",
                None,
            ),
            relationship(
                "relationship-before-gap",
                "relationship-gap-session",
                30,
                "parent-before-gap",
                RelationshipKind::Delegated,
            ),
        ],
    );
    fixture.commit_source(SOURCE_A, vec![source_gap("relationship-gap-marker", 40)]);

    let query = SessionQuery::latest(10);
    let compact = query_sessions(&fixture.compact, &query).unwrap();
    assert_eq!(compact, fixture.v1.query_sessions(&query).unwrap());
    let session = compact
        .sessions
        .iter()
        .find(|session| session.session_id == "relationship-gap-session")
        .unwrap();
    assert!(
        session.lifecycle.is_none(),
        "gap invalidates prior lifecycle"
    );
    assert_eq!(
        session.parent_session_id.as_deref(),
        Some("parent-before-gap"),
        "a source gap must not erase a retained relationship"
    );
    assert_eq!(session.relationship_kind, Some(RelationshipKind::Delegated));
}

#[test]
fn v2_c08_worker_requires_both_anchors() {
    let mut fixture = PairFixture::open("worker-anchors");
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("worker-anchor-activity", "worker-anchor-session", 10),
            lifecycle(
                "worker-with-both-anchors",
                0,
                "worker-anchor-session",
                Some("worker-anchored"),
                Some("turn-anchored"),
                20,
                "running",
                None,
            ),
        ],
    );
    let query = SessionQuery::latest(10);
    let baseline = query_sessions(&fixture.compact, &query).unwrap();
    assert_eq!(baseline, fixture.v1.query_sessions(&query).unwrap());
    assert_eq!(
        baseline.sessions[0].worker_lifecycles.len(),
        1,
        "complete worker/turn anchors retain V1 parity"
    );

    // The writer accepts sparse optional identity columns; an unanchored
    // worker lifecycle must not become a worker fact or share a NULL partition.
    fixture.commit_compact_only(
        SOURCE_A,
        vec![lifecycle(
            "worker-without-turn",
            0,
            "worker-anchor-session",
            Some("worker-unanchored"),
            None,
            30,
            "failed",
            Some("unanchored"),
        )],
    );
    let after = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(after.sessions[0].worker_lifecycles.len(), 1);
    assert_eq!(
        after.sessions[0].worker_lifecycles[0].worker_id.as_deref(),
        Some("worker-anchored")
    );
    assert_eq!(
        after.sessions[0].worker_lifecycles[0].turn_id.as_deref(),
        Some("turn-anchored")
    );
}

#[test]
fn v2_c08_historical_scan_budget() {
    let mut within = PairFixture::open("historical-budget-within");
    within.commit_source(
        SOURCE_A,
        vec![
            activity("within-a", "historical-a", 10),
            activity("within-b", "historical-b", 20),
        ],
    );
    let first_page = query_sessions(&within.compact, &SessionQuery::latest(1)).unwrap();
    assert!(first_page.next_before.is_some());
    assert_eq!(
        first_page,
        within.v1.query_sessions(&SessionQuery::latest(1)).unwrap()
    );
    within.commit_source(SOURCE_A, vec![activity("within-later", "later", 30)]);

    let historical = SessionQuery {
        snapshot_id: Some(first_page.snapshot_id),
        ..SessionQuery::latest(10)
    };
    assert_eq!(
        query_sessions(&within.compact, &historical).unwrap(),
        within.v1.query_sessions(&historical).unwrap(),
        "within-budget pinned historical pages retain V1 parity"
    );
    let historical_cursor = SessionQuery {
        snapshot_id: Some(first_page.snapshot_id),
        before: first_page.next_before.clone(),
        ..SessionQuery::latest(1)
    };
    assert_eq!(
        query_sessions(&within.compact, &historical_cursor).unwrap(),
        within.v1.query_sessions(&historical_cursor).unwrap(),
        "historical cursor pages use the same snapshot watermark"
    );
    let pinned = SessionQuery {
        session_keys: Some(vec![SessionKey {
            harness_id: SOURCE_A.to_owned(),
            session_id: "historical-a".to_owned(),
        }]),
        snapshot_id: Some(first_page.snapshot_id),
        limit: 1,
        ..SessionQuery::latest(1)
    };
    assert_eq!(
        query_sessions(&within.compact, &pinned).unwrap(),
        within.v1.query_sessions(&pinned).unwrap(),
        "within-budget pinned key reads retain V1 parity"
    );
    assert_eq!(
        super::historical_scan_probe_count(
            &within.compact,
            None,
            super::HISTORICAL_SCAN_BUDGET + 1
        )
        .unwrap(),
        3,
        "unpinned preflight reports the exact compact index rows examined"
    );
    let (source_key, session_key): (i64, i64) = within
        .compact
        .query_row(
            "SELECT source.source_key, session.session_key
             FROM agenturm_v2_source_keys AS source
             JOIN agenturm_v2_session_keys AS session USING (source_key)
             WHERE source.source_id = ?1 AND session.session_id = ?2",
            params![SOURCE_A.as_bytes(), b"historical-a".as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        super::historical_scan_probe_count(
            &within.compact,
            Some((source_key, session_key)),
            super::HISTORICAL_SCAN_BUDGET + 1
        )
        .unwrap(),
        1,
        "pinned preflight reports the indexed session range work"
    );

    let mut over = PairFixture::open("historical-budget-over");
    for start in (0..=super::HISTORICAL_SCAN_BUDGET).step_by(2_048) {
        let end = (start + 2_048).min(super::HISTORICAL_SCAN_BUDGET + 1);
        let rows = (start..end)
            .map(|index| {
                activity(
                    &format!("over-budget-{index:05}"),
                    "over-budget-session",
                    index as u64 + 1,
                )
            })
            .collect();
        over.commit_source(SOURCE_A, rows);
    }
    over.commit_source(
        SOURCE_A,
        vec![activity(
            "over-budget-cursor-session",
            "over-budget-cursor",
            (super::HISTORICAL_SCAN_BUDGET + 2) as u64,
        )],
    );
    let first_page = query_sessions(&over.compact, &SessionQuery::latest(1)).unwrap();
    assert!(first_page.next_before.is_some());
    assert_eq!(
        first_page,
        over.v1.query_sessions(&SessionQuery::latest(1)).unwrap()
    );

    // Advance the head so the same cursor/snapshot takes the historical path.
    over.commit_source(
        SOURCE_A,
        vec![activity(
            "over-budget-new-head",
            "over-budget-new-head",
            (super::HISTORICAL_SCAN_BUDGET + 3) as u64,
        )],
    );
    let historical_cursor = SessionQuery {
        snapshot_id: Some(first_page.snapshot_id),
        before: first_page.next_before.clone(),
        ..SessionQuery::latest(1)
    };
    assert!(
        over.v1
            .query_sessions(&historical_cursor)
            .unwrap()
            .next_before
            .is_none(),
        "the V1 oracle still serves the synthetic historical cursor"
    );
    assert!(matches!(
        query_sessions(&over.compact, &historical_cursor),
        Err(StoreError::Invalid(
            "historical session scan budget exceeded"
        ))
    ));

    // Cursor binding is validated before the bounded scan probe.
    let cursor_without_snapshot = SessionQuery {
        snapshot_id: None,
        before: first_page.next_before.clone(),
        ..SessionQuery::latest(1)
    };
    assert!(matches!(
        query_sessions(&over.compact, &cursor_without_snapshot),
        Err(StoreError::Invalid(
            "session cursor snapshot does not match"
        ))
    ));

    let pinned_over_budget = SessionQuery {
        session_keys: Some(vec![SessionKey {
            harness_id: SOURCE_A.to_owned(),
            session_id: "over-budget-session".to_owned(),
        }]),
        snapshot_id: Some(first_page.snapshot_id),
        limit: 1,
        ..SessionQuery::latest(1)
    };
    assert!(matches!(
        query_sessions(&over.compact, &pinned_over_budget),
        Err(StoreError::Invalid(
            "historical session scan budget exceeded"
        ))
    ));
    let (source_key, session_key): (i64, i64) = over
        .compact
        .query_row(
            "SELECT source.source_key, session.session_key
             FROM agenturm_v2_source_keys AS source
             JOIN agenturm_v2_session_keys AS session USING (source_key)
             WHERE source.source_id = ?1 AND session.session_id = ?2",
            params![SOURCE_A.as_bytes(), b"over-budget-session".as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        super::historical_scan_probe_count(&over.compact, None, super::HISTORICAL_SCAN_BUDGET + 1)
            .unwrap(),
        super::HISTORICAL_SCAN_BUDGET + 1,
        "un-pinned over-budget preflight reads no more than budget plus one"
    );
    assert_eq!(
        super::historical_scan_probe_count(
            &over.compact,
            Some((source_key, session_key)),
            super::HISTORICAL_SCAN_BUDGET + 1
        )
        .unwrap(),
        super::HISTORICAL_SCAN_BUDGET + 1,
        "pinned over-budget preflight reads no more than budget plus one"
    );
}

#[test]
fn v2_c08_request() {
    let mut fixture = PairFixture::open("request");
    let approval_id = "a".repeat(64);
    let input_id = "b".repeat(64);
    let legacy_id = "c".repeat(64);
    fixture.commit_source(
        SOURCE_A,
        vec![
            native_request(
                "req-a",
                0,
                "session-r",
                None,
                Some("turn-1"),
                100,
                &approval_id,
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
            native_request(
                "req-b",
                0,
                "session-r",
                None,
                Some("turn-1"),
                110,
                &input_id,
                NativeRequestKind::UserInput,
                NativeRequestState::Requested,
            ),
            stored_row(
                "tool-success",
                0,
                Some("session-r"),
                None,
                Some("turn-1"),
                None,
                120,
                StoredKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                    operation: None,
                },
            ),
            stored_row(
                "codex:rollout:9:lifecycle",
                0,
                Some("session-r"),
                None,
                Some("turn-legacy"),
                None,
                130,
                StoredKind::Lifecycle {
                    state: "paused".into(),
                    reason_code: Some("codex_approval_request".into()),
                },
            ),
            native_request(
                "codex:rollout:9:native-request",
                0,
                "session-r",
                None,
                Some("turn-legacy"),
                130,
                &legacy_id,
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
        ],
    );
    for limit in [1usize, 2, 7] {
        let query = request_query(Some(SOURCE_A), Some("session-r"), None, limit);
        walk_requests_compare(&fixture, query, None);
    }
    let all = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_A), Some("session-r"), None, 10),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        all.pending.len(),
        3,
        "unrelated tool success must not clear waits"
    );
    assert!(all.pending.iter().any(|row| row.event_id == "req-a"));
    assert!(all.pending.iter().any(|row| row.event_id == "req-b"));
    assert!(all.pending.iter().any(|row| {
        row.event_id == "codex:rollout:9:lifecycle"
            && row.reason == "codex_approval_request"
            && row.owner.turn_id.as_deref() == Some("turn-legacy")
    }));
    let before_snapshot = all.snapshot_id;

    // Rebuild helper uses the shared reducer on compact rows and leaves rows equal.
    let head = compact_head(&fixture.compact);
    let index_before = request_index_rows(&fixture.compact, SOURCE_A, "session-r");
    rebuild_request_projection_in_writer(
        &fixture.compact,
        &[(SOURCE_A.to_owned(), "session-r".to_owned())],
        head,
    )
    .unwrap();
    assert_eq!(
        request_index_rows(&fixture.compact, SOURCE_A, "session-r"),
        index_before
    );

    // A late decision closes only the exact request and owner scope.
    fixture.commit_source(
        SOURCE_A,
        vec![
            permission_decision(
                "decide-a",
                "session-r",
                None,
                Some("turn-1"),
                140,
                Some(&approval_id),
                PermissionDecisionKind::Denied,
            ),
            permission_decision(
                "decide-unscoped",
                "session-r",
                None,
                Some("turn-1"),
                150,
                None,
                PermissionDecisionKind::Allowed,
            ),
        ],
    );
    let after_decision = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_A), Some("session-r"), None, 10),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        after_decision,
        fixture
            .v1
            .query_pending_requests(
                &request_query(Some(SOURCE_A), Some("session-r"), None, 10),
                None
            )
            .unwrap()
            .unwrap()
    );
    assert!(
        !after_decision
            .pending
            .iter()
            .any(|row| row.event_id == "req-a")
    );
    assert!(
        after_decision
            .pending
            .iter()
            .any(|row| row.event_id == "req-b")
    );
    assert!(
        after_decision
            .pending
            .iter()
            .any(|row| row.event_id == "codex:rollout:9:lifecycle")
    );

    // Pinned pre-decision snapshot still sees the resolved request.
    let pinned = request_query(Some(SOURCE_A), Some("session-r"), Some(before_snapshot), 10);
    let old = query_pending_requests(&fixture.compact, &pinned, None)
        .unwrap()
        .unwrap();
    assert_eq!(
        old,
        fixture
            .v1
            .query_pending_requests(&pinned, None)
            .unwrap()
            .unwrap()
    );
    assert!(old.pending.iter().any(|row| row.event_id == "req-a"));

    // Terminal lifecycle closes typed waits in that turn only, and the legacy
    // turn closes independently.
    fixture.commit_source(
        SOURCE_A,
        vec![lifecycle(
            "turn-1-completed",
            0,
            "session-r",
            None,
            Some("turn-1"),
            160,
            "completed",
            None,
        )],
    );
    let after_turn = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_A), Some("session-r"), None, 10),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        after_turn,
        fixture
            .v1
            .query_pending_requests(
                &request_query(Some(SOURCE_A), Some("session-r"), None, 10),
                None
            )
            .unwrap()
            .unwrap()
    );
    assert_eq!(after_turn.pending.len(), 1);
    assert_eq!(after_turn.pending[0].event_id, "codex:rollout:9:lifecycle");
    fixture.commit_source(
        SOURCE_A,
        vec![lifecycle(
            "legacy-completed",
            0,
            "session-r",
            None,
            Some("turn-legacy"),
            170,
            "completed",
            None,
        )],
    );
    let closed = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_A), Some("session-r"), None, 10),
        None,
    )
    .unwrap()
    .unwrap();
    assert!(closed.pending.is_empty());
    assert_eq!(
        closed,
        fixture
            .v1
            .query_pending_requests(
                &request_query(Some(SOURCE_A), Some("session-r"), None, 10),
                None
            )
            .unwrap()
            .unwrap()
    );
}

#[test]
fn v2_c08_collision() {
    let mut fixture = PairFixture::open("collision");
    let shared_request = "d".repeat(64);
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("same-activity", "same-session", 100),
            lifecycle(
                "same-lifecycle",
                0,
                "same-session",
                None,
                Some("same-turn"),
                110,
                "failed",
                Some("codex_task_failed"),
            ),
            relationship(
                "same-relationship",
                "same-session",
                120,
                "parent-a",
                RelationshipKind::Delegated,
            ),
            native_request(
                "same-request",
                0,
                "same-session",
                None,
                Some("turn-req"),
                130,
                &shared_request,
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
        ],
    );
    fixture.commit_source(
        SOURCE_B,
        vec![
            activity("same-activity", "same-session", 90),
            lifecycle(
                "same-lifecycle",
                0,
                "same-session",
                None,
                Some("same-turn"),
                95,
                "running",
                None,
            ),
            relationship(
                "same-relationship",
                "same-session",
                96,
                "parent-b",
                RelationshipKind::Forked,
            ),
            native_request(
                "same-request",
                0,
                "same-session",
                None,
                Some("turn-req"),
                97,
                &shared_request,
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
        ],
    );
    let page = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        page,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    assert_eq!(page.sessions.len(), 2);
    assert_eq!(page.sessions[0].harness_id.as_str(), SOURCE_A);
    assert_eq!(page.sessions[1].harness_id.as_str(), SOURCE_B);
    assert_eq!(page.sessions[0].session_id, "same-session");
    assert_eq!(page.sessions[1].session_id, "same-session");
    assert_eq!(page.sessions[0].lifecycle.as_ref().unwrap().state, "failed");
    assert_eq!(
        page.sessions[1].lifecycle.as_ref().unwrap().state,
        "running"
    );
    assert_eq!(
        page.sessions[0].parent_session_id.as_deref(),
        Some("parent-a")
    );
    assert_eq!(
        page.sessions[1].parent_session_id.as_deref(),
        Some("parent-b")
    );
    assert_eq!(
        page.sessions[0].relationship_kind,
        Some(RelationshipKind::Delegated)
    );
    assert_eq!(
        page.sessions[1].relationship_kind,
        Some(RelationshipKind::Forked)
    );

    let allowed_a = BTreeSet::from([ExtensionId::parse(SOURCE_A).unwrap()]);
    let allowed_b = BTreeSet::from([ExtensionId::parse(SOURCE_B).unwrap()]);
    let scoped_a =
        query_sessions_from_sources(&fixture.compact, &SessionQuery::latest(10), &allowed_a)
            .unwrap();
    let scoped_b =
        query_sessions_from_sources(&fixture.compact, &SessionQuery::latest(10), &allowed_b)
            .unwrap();
    assert_eq!(scoped_a.sessions.len(), 1);
    assert_eq!(scoped_b.sessions.len(), 1);
    assert_eq!(scoped_a.sessions[0].harness_id.as_str(), SOURCE_A);
    assert_eq!(scoped_b.sessions[0].harness_id.as_str(), SOURCE_B);

    let pinned = SessionQuery {
        session_keys: Some(vec![SessionKey {
            harness_id: SOURCE_A.into(),
            session_id: "same-session".into(),
        }]),
        ..SessionQuery::latest(1)
    };
    let pinned_a = query_sessions(&fixture.compact, &pinned).unwrap();
    assert_eq!(pinned_a, fixture.v1.query_sessions(&pinned).unwrap());
    assert_eq!(pinned_a.sessions.len(), 1);
    assert_eq!(pinned_a.sessions[0].harness_id.as_str(), SOURCE_A);

    let requests =
        query_pending_requests(&fixture.compact, &request_query(None, None, None, 10), None)
            .unwrap()
            .unwrap();
    assert_eq!(
        requests,
        fixture
            .v1
            .query_pending_requests(&request_query(None, None, None, 10), None)
            .unwrap()
            .unwrap()
    );
    assert_eq!(requests.pending.len(), 2);
    assert_eq!(requests.pending[0].owner.harness_id.as_str(), SOURCE_B);
    assert_eq!(requests.pending[1].owner.harness_id.as_str(), SOURCE_A);

    // A decision with the same request ID in source A must not clear source B.
    fixture.commit_source(
        SOURCE_A,
        vec![permission_decision(
            "decision-a",
            "same-session",
            None,
            Some("turn-req"),
            200,
            Some(&shared_request),
            PermissionDecisionKind::Allowed,
        )],
    );
    let remaining_b = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_B), None, None, 10),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(remaining_b.pending.len(), 1);
    assert_eq!(remaining_b.pending[0].owner.harness_id.as_str(), SOURCE_B);
    assert_eq!(
        remaining_b,
        fixture
            .v1
            .query_pending_requests(&request_query(Some(SOURCE_B), None, None, 10), None)
            .unwrap()
            .unwrap()
    );
    let remaining_a = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_A), None, None, 10),
        None,
    )
    .unwrap()
    .unwrap();
    assert!(remaining_a.pending.is_empty());
}

#[test]
fn v2_c08_parity() {
    let mut fixture = PairFixture::open("parity");
    for (source, base) in [
        (SOURCE_C, 900u64),
        (SOURCE_A, 1_000u64),
        (SOURCE_B, 1_100u64),
    ] {
        let tag = source.rsplit('-').next().unwrap();
        fixture.commit_source(
            source,
            vec![
                activity(&format!("{tag}-activity-1"), "shared", base + 10),
                activity(
                    &format!("{tag}-activity-2"),
                    &format!("only-{tag}"),
                    base + 20,
                ),
                lifecycle(
                    &format!("{tag}-life"),
                    0,
                    "shared",
                    None,
                    Some("turn-shared"),
                    base + 30,
                    "running",
                    None,
                ),
                lifecycle(
                    &format!("{tag}-worker-life"),
                    0,
                    "shared",
                    Some("worker-a"),
                    Some("turn-shared"),
                    base + 40,
                    "failed",
                    Some("boom"),
                ),
                relationship(
                    &format!("{tag}-rel"),
                    "shared",
                    base + 50,
                    &format!("parent-{tag}"),
                    RelationshipKind::Delegated,
                ),
                native_request(
                    &format!("{tag}-req"),
                    0,
                    "shared",
                    None,
                    Some("turn-req"),
                    base + 60,
                    &format!("{:064x}", base + 7),
                    NativeRequestKind::Approval,
                    NativeRequestState::Requested,
                ),
            ],
        );
    }
    // One correction and one late result.
    fixture.commit_source(
        SOURCE_A,
        vec![
            lifecycle(
                "a-life",
                1,
                "shared",
                None,
                Some("turn-shared"),
                base_time(1_005),
                "completed",
                None,
            ),
            permission_decision(
                "a-decision",
                "shared",
                None,
                Some("turn-req"),
                base_time(1_070),
                Some(&format!("{:064x}", 1_000 + 7)),
                PermissionDecisionKind::Denied,
            ),
        ],
    );
    let allowed_mixed = BTreeSet::from([
        ExtensionId::parse(SOURCE_A).unwrap(),
        ExtensionId::parse(SOURCE_C).unwrap(),
    ]);
    for query in [
        SessionQuery::latest(1),
        SessionQuery::latest(2),
        SessionQuery::latest(7),
        SessionQuery {
            harness_id: Some(SOURCE_A.into()),
            ..SessionQuery::latest(2)
        },
        SessionQuery {
            harness_id: Some(SOURCE_B.into()),
            ..SessionQuery::latest(7)
        },
    ] {
        walk_sessions_compare(&fixture, query.clone(), false, None);
        walk_sessions_compare(&fixture, query.clone(), true, None);
        walk_sessions_compare(&fixture, query.clone(), false, Some(&allowed_mixed));
        walk_sessions_compare(&fixture, query, false, Some(&BTreeSet::new()));
    }
    assert_eq!(
        session_roster_preview(&fixture.compact, 7).unwrap(),
        fixture.v1.session_roster_preview(7).unwrap()
    );
    for query in [
        request_query(None, None, None, 1),
        request_query(None, None, None, 7),
        request_query(Some(SOURCE_A), None, None, 2),
        request_query(Some(SOURCE_A), Some("shared"), None, 7),
    ] {
        walk_requests_compare(&fixture, query.clone(), None);
        walk_requests_compare(&fixture, query, Some(&allowed_mixed));
        walk_requests_compare(
            &fixture,
            request_query(None, None, None, 7),
            Some(&BTreeSet::new()),
        );
    }

    // Pinned identities, including duplicate keys, share snapshot and ordering.
    let current = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    let pinned = SessionQuery {
        session_keys: Some(vec![
            SessionKey {
                harness_id: SOURCE_A.into(),
                session_id: "shared".into(),
            },
            SessionKey {
                harness_id: SOURCE_B.into(),
                session_id: "shared".into(),
            },
            SessionKey {
                harness_id: SOURCE_A.into(),
                session_id: "shared".into(),
            },
            SessionKey {
                harness_id: SOURCE_C.into(),
                session_id: "missing".into(),
            },
        ]),
        ..SessionQuery::latest(4)
    };
    let compact_pinned = query_sessions(&fixture.compact, &pinned).unwrap();
    assert_eq!(compact_pinned, fixture.v1.query_sessions(&pinned).unwrap());
    assert_eq!(compact_pinned.sessions.len(), 2);
    assert_eq!(compact_pinned.snapshot_id, current.snapshot_id);
    assert!(compact_pinned.next_before.is_none());

    // Active ingestion keeps an older snapshot and cursor stable.
    let first_query = SessionQuery::latest(1);
    let first = query_sessions(&fixture.compact, &first_query).unwrap();
    let cursor = first
        .next_before
        .clone()
        .expect("second session page exists");
    let old_snapshot = first.snapshot_id;
    fixture.commit_source(
        SOURCE_B,
        vec![
            activity("late-activity", "late-session", base_time(2_000)),
            lifecycle(
                "late-life",
                0,
                "late-session",
                None,
                Some("late-turn"),
                base_time(2_010),
                "running",
                None,
            ),
        ],
    );
    let continuation = SessionQuery {
        snapshot_id: Some(old_snapshot),
        before: Some(cursor),
        ..first_query.clone()
    };
    assert_eq!(
        query_sessions(&fixture.compact, &continuation).unwrap(),
        fixture.v1.query_sessions(&continuation).unwrap()
    );
    let latest = query_sessions(&fixture.compact, &first_query).unwrap();
    assert_eq!(latest, fixture.v1.query_sessions(&first_query).unwrap());
    assert_eq!(latest.sessions[0].session_id, "late-session");
    assert_ne!(latest.snapshot_id, old_snapshot);

    // Historical pinned keys use observation aggregates, not current summaries.
    let historical_pin = SessionQuery {
        snapshot_id: Some(old_snapshot),
        session_keys: pinned.session_keys.clone(),
        ..SessionQuery::latest(4)
    };
    assert_eq!(
        query_sessions(&fixture.compact, &historical_pin).unwrap(),
        fixture.v1.query_sessions(&historical_pin).unwrap()
    );
}

fn base_time(offset: u64) -> u64 {
    1_000_000 + offset
}

#[test]
fn v2_c08_backfill() {
    let mut fixture = PairFixture::open("backfill");
    let tag_source = SOURCE_A;
    fixture.commit_source(
        tag_source,
        vec![
            activity("b-activity-a", "session-a", 100),
            lifecycle(
                "b-life-a",
                0,
                "session-a",
                None,
                Some("turn-a"),
                110,
                "running",
                None,
            ),
            activity("b-activity-b", "session-b", 200),
            native_request(
                "b-request-b",
                0,
                "session-b",
                None,
                Some("turn-b"),
                220,
                &"e".repeat(64),
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
        ],
    );
    let ready = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        ready,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    let old_snapshot = ready.snapshot_id;

    // Simulate an incomplete V1 catalog backfill: the V1 reader must use its
    // historical aggregate fallback while compact summaries remain current.
    fixture
        .v1
        .connection
        .execute_batch(
            "UPDATE agenturm_session_catalog_state
                SET ready = 0, legacy_watermark = 0, position = NULL,
                    end_position = '[\"session-b\",200,\"b-activity-b\",0,0]'
              WHERE singleton = 1;
             DELETE FROM agenturm_session_summaries;",
        )
        .unwrap();
    assert_eq!(
        query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap(),
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    assert_eq!(
        query_roster_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap(),
        fixture
            .v1
            .query_roster_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    assert_eq!(
        query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap(),
        ready
    );

    // Active ingestion during the incomplete build stays identical.
    fixture.commit_source(
        tag_source,
        vec![
            lifecycle(
                "b-life-a",
                1,
                "session-a",
                None,
                Some("turn-a2"),
                150,
                "completed",
                None,
            ),
            activity("b-activity-c", "session-c", 300),
            stored_row(
                "b-pending-a",
                0,
                Some("session-a"),
                None,
                Some("turn-a3"),
                None,
                310,
                StoredKind::Lifecycle {
                    state: "paused".into(),
                    reason_code: Some("codex_approval_request".into()),
                },
            ),
        ],
    );
    let current = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        current,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    let historical = SessionQuery {
        snapshot_id: Some(old_snapshot),
        ..SessionQuery::latest(10)
    };
    assert_eq!(
        query_sessions(&fixture.compact, &historical).unwrap(),
        fixture.v1.query_sessions(&historical).unwrap()
    );
    let pinned = SessionQuery {
        snapshot_id: Some(old_snapshot),
        session_keys: Some(vec![SessionKey {
            harness_id: tag_source.into(),
            session_id: "session-a".into(),
        }]),
        ..SessionQuery::latest(1)
    };
    assert_eq!(
        query_sessions(&fixture.compact, &pinned).unwrap(),
        fixture.v1.query_sessions(&pinned).unwrap()
    );
    walk_requests_compare(&fixture, request_query(None, None, None, 1), None);
    // Compact candidate has no legacy catalog-build fallback page.
    assert!(
        super::recent_sessions_during_catalog_build(&fixture.compact)
            .unwrap()
            .is_none()
    );
}

#[test]
fn v2_c08_denied() {
    let mut fixture = PairFixture::open("denied");
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("a-old-1", "a-session-1", 100),
            activity("a-old-2", "a-session-2", 110),
            activity("a-new", "a-session-3", 120),
        ],
    );
    fixture.commit_source(
        SOURCE_B,
        vec![
            activity("b-new-1", "b-session-1", 900),
            activity("b-new-2", "b-session-2", 910),
            native_request(
                "b-request",
                0,
                "b-session-1",
                None,
                Some("turn-b"),
                920,
                &"f".repeat(64),
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
        ],
    );
    fixture.commit_source(
        SOURCE_A,
        vec![native_request(
            "a-request",
            0,
            "a-session-1",
            None,
            Some("turn-a"),
            130,
            &"1".repeat(64),
            NativeRequestKind::UserInput,
            NativeRequestState::Requested,
        )],
    );
    let allowed_a = BTreeSet::from([ExtensionId::parse(SOURCE_A).unwrap()]);
    let empty = BTreeSet::new();
    let query = SessionQuery::latest(2);
    let allowed_page = query_sessions_from_sources(&fixture.compact, &query, &allowed_a).unwrap();
    assert_eq!(
        allowed_page,
        fixture
            .v1
            .query_sessions_from_sources(&query, &allowed_a)
            .unwrap()
    );
    assert_eq!(allowed_page.sessions.len(), 2);
    assert!(
        allowed_page
            .sessions
            .iter()
            .all(|session| session.harness_id.as_str() == SOURCE_A)
    );
    assert!(allowed_page.next_before.is_some());
    walk_sessions_compare(&fixture, query.clone(), false, Some(&allowed_a));
    let empty_page = query_sessions_from_sources(&fixture.compact, &query, &empty).unwrap();
    assert!(empty_page.sessions.is_empty());
    assert!(empty_page.next_before.is_none());
    let denied_source = SessionQuery {
        harness_id: Some(SOURCE_B.into()),
        ..SessionQuery::latest(2)
    };
    let denied_page =
        query_sessions_from_sources(&fixture.compact, &denied_source, &allowed_a).unwrap();
    assert!(denied_page.sessions.is_empty());
    assert_eq!(
        denied_page,
        fixture
            .v1
            .query_sessions_from_sources(&denied_source, &allowed_a)
            .unwrap()
    );

    // Unauthorized pinned keys fail before any data is returned.
    let denied_pin = SessionQuery {
        session_keys: Some(vec![SessionKey {
            harness_id: SOURCE_B.into(),
            session_id: "b-session-1".into(),
        }]),
        ..SessionQuery::latest(1)
    };
    let left = error_text(query_sessions_from_sources(
        &fixture.compact,
        &denied_pin,
        &allowed_a,
    ));
    let right = error_text(
        fixture
            .v1
            .query_sessions_from_sources(&denied_pin, &allowed_a),
    );
    assert_eq!(left, right);
    assert!(left.contains("pinned session source is not allowed"));

    // Request pages filter authorized sources before the page limit and reject
    // explicitly denied sources.
    let request = request_query(None, None, None, 1);
    let first = query_pending_requests(&fixture.compact, &request, Some(&allowed_a))
        .unwrap()
        .unwrap();
    assert_eq!(first.pending.len(), 1);
    assert_eq!(first.pending[0].owner.harness_id.as_str(), SOURCE_A);
    assert_eq!(
        first,
        fixture
            .v1
            .query_pending_requests(&request, Some(&allowed_a))
            .unwrap()
            .unwrap()
    );
    walk_requests_compare(
        &fixture,
        request_query(None, None, None, 7),
        Some(&allowed_a),
    );
    let denied_request = request_query(Some(SOURCE_B), None, None, 7);
    let left = error_text(query_pending_requests(
        &fixture.compact,
        &denied_request,
        Some(&allowed_a),
    ));
    let right = error_text(
        fixture
            .v1
            .query_pending_requests(&denied_request, Some(&allowed_a)),
    );
    assert_eq!(left, right);

    // Changing the bound scope invalidates a cursor.
    let first_request = request_query(None, None, None, 1);
    let page = query_pending_requests(&fixture.compact, &first_request, None)
        .unwrap()
        .unwrap();
    let mut changed = first_request;
    changed.after = page.next;
    let with_allowed = query_pending_requests(&fixture.compact, &changed, Some(&allowed_a));
    assert_eq!(
        error_text(with_allowed),
        error_text(
            fixture
                .v1
                .query_pending_requests(&changed, Some(&allowed_a))
        )
    );
    assert!(
        error_kind(query_pending_requests(
            &fixture.compact,
            &changed,
            Some(&allowed_a)
        )) == "invalid"
    );

    // Native attention scope binds both source and collector allowlists.
    let native_denied = native_query(Some(SOURCE_B), None, None, 7);
    let left = error_text(query_native_attention(
        &fixture.compact,
        &native_denied,
        Some(&allowed_a),
    ));
    let right = error_text(
        fixture
            .v1
            .query_native_attention(&native_denied, Some(&allowed_a)),
    );
    assert_eq!(left, right);
    let empty_native = query_native_attention(
        &fixture.compact,
        &native_query(None, None, None, 7),
        Some(&empty),
    )
    .unwrap();
    assert!(empty_native.pending.is_empty());
    assert!(!empty_native.truncated);
}

#[test]
fn v2_c08_empty() {
    let fixture = PairFixture::open("empty");
    let query = SessionQuery::latest(1);
    let compact = query_sessions(&fixture.compact, &query).unwrap();
    let v1 = fixture.v1.query_sessions(&query).unwrap();
    assert_eq!(compact, v1);
    assert!(compact.sessions.is_empty());
    for limit in [1usize, 256] {
        assert_eq!(
            query_sessions(&fixture.compact, &SessionQuery::latest(limit)).unwrap(),
            fixture
                .v1
                .query_sessions(&SessionQuery::latest(limit))
                .unwrap()
        );
        assert_eq!(
            session_roster_preview(&fixture.compact, limit).unwrap(),
            fixture.v1.session_roster_preview(limit).unwrap()
        );
    }
    let requests =
        query_pending_requests(&fixture.compact, &request_query(None, None, None, 7), None)
            .unwrap()
            .unwrap();
    assert!(requests.pending.is_empty());
    assert!(requests.next.is_none());
    assert_eq!(
        requests,
        fixture
            .v1
            .query_pending_requests(&request_query(None, None, None, 7), None)
            .unwrap()
            .unwrap()
    );
    let native =
        query_native_attention(&fixture.compact, &native_query(None, None, None, 7), None).unwrap();
    assert!(native.pending.is_empty());
    assert!(!native.truncated);
    assert_eq!(
        native.pending,
        fixture
            .v1
            .query_native_attention(&native_query(None, None, None, 7), None)
            .unwrap()
            .pending
    );
    let anchor = crate::WorkspaceAnchor {
        harness_id: ExtensionId::parse(SOURCE_A).unwrap(),
        session_id: "session".into(),
        turn_id: None,
        worker_id: None,
    };
    assert!(
        !contains_native_attention_event(
            &fixture.compact,
            &anchor,
            "native-attention:ignored",
            0,
            None
        )
        .unwrap()
    );

    // Validation parity for invalid page limits, identifiers and cursors.
    for bad_limit in [0usize, 257] {
        let bad = SessionQuery::latest(bad_limit);
        assert_eq!(
            error_text(query_sessions(&fixture.compact, &bad)),
            error_text(fixture.v1.query_sessions(&bad))
        );
    }
    let bad_source = SessionQuery {
        harness_id: Some("bad source".into()),
        ..SessionQuery::latest(1)
    };
    assert_eq!(
        error_text(query_sessions(&fixture.compact, &bad_source)),
        error_text(fixture.v1.query_sessions(&bad_source))
    );
    let empty_pins = SessionQuery {
        session_keys: Some(Vec::new()),
        ..SessionQuery::latest(1)
    };
    assert_eq!(
        error_text(query_sessions(&fixture.compact, &empty_pins)),
        error_text(fixture.v1.query_sessions(&empty_pins))
    );
    let too_many = SessionQuery {
        session_keys: Some(
            (0..201usize)
                .map(|index| SessionKey {
                    harness_id: SOURCE_A.into(),
                    session_id: format!("s-{index}"),
                })
                .collect(),
        ),
        limit: 256,
        ..SessionQuery::latest(256)
    };
    assert_eq!(
        error_text(query_sessions(&fixture.compact, &too_many)),
        error_text(fixture.v1.query_sessions(&too_many))
    );
    let future = SessionQuery {
        snapshot_id: Some(ReadSnapshot::new(1, None)),
        ..SessionQuery::latest(1)
    };
    assert_eq!(
        error_text(query_sessions(&fixture.compact, &future)),
        error_text(fixture.v1.query_sessions(&future))
    );
    let before = SessionPosition {
        observed_at_unix_ns: 1,
        harness_id: SOURCE_A.into(),
        session_id: "s".into(),
        snapshot_id: ReadSnapshot::new(0, None),
    };
    let bad_cursor = SessionQuery {
        before: Some(before),
        snapshot_id: Some(ReadSnapshot::new(1, None)),
        ..SessionQuery::latest(1)
    };
    assert_eq!(
        error_text(query_sessions(&fixture.compact, &bad_cursor)),
        error_text(fixture.v1.query_sessions(&bad_cursor))
    );
    for bad_request in [
        request_query(None, None, None, 0),
        request_query(None, None, None, 1_001),
        request_query(None, Some("session"), None, 1),
        request_query(Some(SOURCE_A), Some("bad\u{0007}session"), None, 1),
    ] {
        assert_eq!(
            error_text(query_pending_requests(&fixture.compact, &bad_request, None)),
            error_text(fixture.v1.query_pending_requests(&bad_request, None))
        );
    }
    for bad_native in [
        native_query(None, None, None, 0),
        native_query(None, None, None, 1_001),
        native_query(None, Some("session"), None, 1),
        native_query(Some(SOURCE_A), Some("bad\u{0007}session"), None, 1),
    ] {
        assert_eq!(
            error_text(query_native_attention(&fixture.compact, &bad_native, None)),
            error_text(fixture.v1.query_native_attention(&bad_native, None))
        );
    }

    // Replaced and expired compact snapshots fail closed.
    fixture
        .compact
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('read_incarnation', '0123456789abcdef0123456789abcdef')",
            [],
        )
        .unwrap();
    assert!(matches!(
        query_sessions(
            &fixture.compact,
            &SessionQuery {
                snapshot_id: Some(ReadSnapshot::new(0, None)),
                ..SessionQuery::latest(1)
            }
        ),
        Err(StoreError::SnapshotReplaced)
    ));
    let current = v2_admission::resolve_compact_snapshot(&fixture.compact, None)
        .unwrap()
        .0;
    fixture
        .compact
        .execute(
            "UPDATE agenturm_retention_state
             SET snapshot_offset = 5, minimum_snapshot_id = 6 WHERE singleton = 1",
            [],
        )
        .unwrap();
    assert!(matches!(
        query_sessions(
            &fixture.compact,
            &SessionQuery {
                snapshot_id: Some(current),
                ..SessionQuery::latest(1)
            }
        ),
        Err(StoreError::ExpiredHistorySnapshot { .. })
    ));
    assert!(matches!(
        query_pending_requests(
            &fixture.compact,
            &request_query(None, None, Some(current), 1),
            None
        ),
        Err(StoreError::ExpiredHistorySnapshot { .. })
    ));
    assert!(matches!(
        query_native_attention(
            &fixture.compact,
            &native_query(None, None, Some(current), 1),
            None
        ),
        Err(StoreError::ExpiredHistorySnapshot { .. })
    ));
}

#[test]
fn v2_c08_codes_and_read_only() {
    let mut fixture = PairFixture::open("codes");
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("code-activity", "session-codes", 100),
            lifecycle(
                "code-life",
                0,
                "session-codes",
                None,
                Some("turn-code"),
                110,
                "completed",
                Some("done"),
            ),
            native_request(
                "code-request",
                0,
                "session-codes",
                None,
                Some("turn-code"),
                120,
                &"2".repeat(64),
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
        ],
    );
    let page = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(
        page,
        fixture
            .v1
            .query_sessions(&SessionQuery::latest(10))
            .unwrap()
    );
    assert_eq!(
        page.sessions[0].lifecycle.as_ref().unwrap().state,
        "completed"
    );
    assert_eq!(
        page.sessions[0]
            .lifecycle
            .as_ref()
            .unwrap()
            .reason_code
            .as_deref(),
        Some("done")
    );

    // Corrupt kind/state code must fail closed instead of guessing a state.
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET state_code = ?1
             WHERE event_id = 'code-life'",
            params![v2_kind::STATE_CODE_FAILED],
        )
        .unwrap();
    assert!(query_sessions(&fixture.compact, &SessionQuery::latest(10)).is_err());
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET state_code = ?1
             WHERE event_id = 'code-life'",
            params![v2_kind::STATE_CODE_COMPLETED],
        )
        .unwrap();

    // Corrupt dictionary identity bytes fail closed when reverse-mapped.
    fixture
        .compact
        .execute("UPDATE agenturm_v2_session_keys SET session_id = X'FF'", [])
        .unwrap();
    assert!(query_sessions(&fixture.compact, &SessionQuery::latest(10)).is_err());
    fixture
        .compact
        .execute(
            "UPDATE agenturm_v2_session_keys SET session_id = ?1",
            params![b"session-codes".as_slice()],
        )
        .unwrap();

    // Read-only connection serves the same page without mutation.
    let reader = Connection::open_with_flags(
        fixture._scratch.compact_db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open compact read-only connection");
    assert_eq!(
        query_sessions(&reader, &SessionQuery::latest(10)).unwrap(),
        page
    );
    assert_eq!(
        query_pending_requests(
            &reader,
            &request_query(Some(SOURCE_A), None, None, 10),
            None
        )
        .unwrap(),
        query_pending_requests(
            &fixture.compact,
            &request_query(Some(SOURCE_A), None, None, 10),
            None
        )
        .unwrap()
    );
}

#[test]
fn v2_c08_attention() {
    let mut fixture = PairFixture::open("attention");
    fixture.commit_source(
        SOURCE_A,
        vec![stored_row(
            "anchor",
            0,
            Some("attn-session"),
            None,
            Some("attn-turn"),
            None,
            100,
            StoredKind::Activity {
                category: "work".into(),
            },
        )],
    );
    // Install the existing native attention bridge tables alongside compact storage.
    crate::native_attention::create_schema(&fixture.compact)
        .expect("create native attention tables in compact fixture");
    let request_digest: [u8; 32] = Sha256::digest(b"native-request").into();
    let collector = ExtensionId::parse(COLLECTOR).unwrap();
    let sender = "1".repeat(32);
    let event_id = format!("native-attention:{}", "a".repeat(64));
    // Allocate a matching history sequence in both stores by committing an
    // unrelated observation batch.
    fixture.commit_source(SOURCE_B, vec![activity("bridge-batch", "bridge", 50)]);
    let bridge_sequence = compact_head(&fixture.compact);
    fixture
        .compact
        .execute(
            "INSERT INTO agenturm_native_attention_senders
                (collector_id, sender_id, scope_digest, last_sequence)
             VALUES (?1, ?2, ?3, 1)",
            params![COLLECTOR, sender, [0u8; 32].as_slice()],
        )
        .unwrap();
    fixture
        .compact
        .execute(
            "INSERT INTO agenturm_native_attention_events
                (event_id, event_digest, collector_id, sender_id, source_sequence,
                 history_sequence, kind, request_digest, receipt_time_unix_ns,
                 source_time_unix_ns, source_id, session_id, turn_id, worker_id)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, 'approval_requested', ?6, 200, 0, ?7, ?8, ?9, NULL)",
            params![
                event_id,
                [1u8; 32].as_slice(),
                COLLECTOR,
                sender,
                bridge_sequence,
                request_digest.as_slice(),
                SOURCE_A,
                "attn-session",
                "attn-turn"
            ],
        )
        .unwrap();
    let page = query_native_attention(
        &fixture.compact,
        &native_query(Some(SOURCE_A), Some("attn-session"), None, 7),
        None,
    )
    .unwrap();
    assert_eq!(page.pending.len(), 1);
    assert_eq!(page.pending[0].event_id, event_id);
    assert_eq!(page.pending[0].kind, NativeAttentionKind::ApprovalRequested);
    assert_eq!(
        page.pending[0].scope,
        NativeAttentionScope {
            source_id: SOURCE_A.into(),
            session_id: "attn-session".into(),
            turn_id: "attn-turn".into(),
            worker_id: None,
        }
    );
    let allowed_both = BTreeSet::from([collector.clone(), ExtensionId::parse(SOURCE_A).unwrap()]);
    assert_eq!(
        query_native_attention(
            &fixture.compact,
            &native_query(Some(SOURCE_A), Some("attn-session"), None, 7),
            Some(&allowed_both)
        )
        .unwrap()
        .pending
        .len(),
        1
    );
    let allowed_target = BTreeSet::from([ExtensionId::parse(SOURCE_A).unwrap()]);
    assert!(
        query_native_attention(
            &fixture.compact,
            &native_query(Some(SOURCE_A), Some("attn-session"), None, 7),
            Some(&allowed_target)
        )
        .unwrap()
        .pending
        .is_empty()
    );
    let anchor = crate::WorkspaceAnchor {
        harness_id: ExtensionId::parse(SOURCE_A).unwrap(),
        session_id: "attn-session".into(),
        worker_id: None,
        turn_id: Some("attn-turn".into()),
    };
    assert!(
        contains_native_attention_event(
            &fixture.compact,
            &anchor,
            &event_id,
            0,
            Some(&allowed_both)
        )
        .unwrap()
    );
    assert!(
        !contains_native_attention_event(
            &fixture.compact,
            &anchor,
            &event_id,
            0,
            Some(&allowed_target)
        )
        .unwrap()
    );
    assert!(
        !contains_native_attention_event(
            &fixture.compact,
            &anchor,
            &event_id,
            1,
            Some(&allowed_both)
        )
        .unwrap()
    );

    // The bridge row is merged into pending requests when allowed, and its
    // scope requires both collector and target.
    let request_page = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_A), Some("attn-session"), None, 7),
        Some(&allowed_both),
    )
    .unwrap()
    .unwrap();
    assert!(
        request_page
            .pending
            .iter()
            .any(|row| row.event_id == event_id && row.reason == "native_approval_request")
    );
    let request_hidden = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_A), Some("attn-session"), None, 7),
        Some(&allowed_target),
    )
    .unwrap()
    .unwrap();
    assert!(
        !request_hidden
            .pending
            .iter()
            .any(|row| row.event_id == event_id)
    );

    // Snapshot before the bridge event stays stable, and a resolution closes
    // the current view only after its admitted sequence.
    let old_snapshot = ReadSnapshot::new((bridge_sequence - 1) as u64, None);
    let old_page = query_native_attention(
        &fixture.compact,
        &native_query(Some(SOURCE_A), Some("attn-session"), Some(old_snapshot), 7),
        Some(&allowed_both),
    )
    .unwrap();
    assert!(old_page.pending.is_empty());
    fixture.commit_source(SOURCE_B, vec![activity("resolution-batch", "bridge", 60)]);
    let resolution_sequence = compact_head(&fixture.compact);
    fixture
        .compact
        .execute(
            "INSERT INTO agenturm_native_attention_events
                (event_id, event_digest, collector_id, sender_id, source_sequence,
                 history_sequence, kind, request_digest, receipt_time_unix_ns,
                 source_time_unix_ns, source_id, session_id, turn_id, worker_id)
             VALUES (?1, ?2, ?3, ?4, 2, ?5, 'request_resolved', ?6, NULL, NULL, NULL, NULL, NULL, NULL)",
            params![
                format!("native-attention:{}", "b".repeat(64)),
                [2u8; 32].as_slice(),
                COLLECTOR,
                sender,
                resolution_sequence,
                request_digest.as_slice()
            ],
        )
        .unwrap();
    let latest = query_native_attention(
        &fixture.compact,
        &native_query(Some(SOURCE_A), Some("attn-session"), None, 7),
        Some(&allowed_both),
    )
    .unwrap();
    assert!(latest.pending.is_empty());
    let pinned = query_native_attention(
        &fixture.compact,
        &native_query(
            Some(SOURCE_A),
            Some("attn-session"),
            Some(page.snapshot_id),
            7,
        ),
        Some(&allowed_both),
    )
    .unwrap();
    assert_eq!(pinned.pending.len(), 1);
}

#[test]
fn v2_c08_recompute_summary() {
    let mut fixture = PairFixture::open("recompute");
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("one", "keep", 100),
            activity("two", "keep", 200),
            activity("three", "gone", 300),
        ],
    );
    let before = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(before.sessions.len(), 2);
    // Simulate retention removing the only row of one session, then recompute
    // only that affected key.
    fixture
        .compact
        .execute(
            "DELETE FROM agenturm_observations WHERE event_id = 'three'",
            [],
        )
        .unwrap();
    recompute_session_summaries(
        &fixture.compact,
        &[(SOURCE_A.to_owned(), "gone".to_owned())],
    )
    .unwrap();
    let after = query_sessions(&fixture.compact, &SessionQuery::latest(10)).unwrap();
    assert_eq!(after.sessions.len(), 1);
    assert_eq!(after.sessions[0].session_id, "keep");
    assert_eq!(after.sessions[0].review_version.retained_observations, 2);
    assert_eq!(
        recompute_session_summaries(&fixture.compact, &[]).unwrap(),
        ()
    );
}

#[test]
fn v2_c08_rebuild() {
    let mut fixture = PairFixture::open("rebuild");
    let request_a = "3".repeat(64);
    let request_b = "4".repeat(64);
    fixture.commit_source(
        SOURCE_A,
        vec![
            native_request(
                "rebuild-request",
                0,
                "rebuild-session",
                None,
                Some("turn-one"),
                100,
                &request_a,
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
            stored_row(
                "rebuild-tool",
                0,
                Some("rebuild-session"),
                None,
                Some("turn-one"),
                None,
                110,
                StoredKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                    operation: None,
                },
            ),
            native_request(
                "other-request",
                0,
                "other-session",
                None,
                Some("turn-other"),
                120,
                &request_b,
                NativeRequestKind::UserInput,
                NativeRequestState::Requested,
            ),
        ],
    );
    let head = compact_head(&fixture.compact);
    let other_before = request_index_rows(&fixture.compact, SOURCE_A, "other-session");
    assert!(!other_before.is_empty());
    fixture
        .compact
        .execute(
            "DELETE FROM agenturm_request_index
             WHERE source_id = ?1 AND session_id = 'rebuild-session'",
            [SOURCE_A],
        )
        .unwrap();
    let keys = affected_request_sessions(&fixture.compact, SOURCE_A, &["rebuild-request"]).unwrap();
    assert_eq!(
        keys,
        vec![(SOURCE_A.to_owned(), "rebuild-session".to_owned())]
    );
    assert_eq!(
        request_index_rows(&fixture.compact, SOURCE_A, "other-session"),
        other_before
    );
    assert!(matches!(
        rebuild_request_projection(&fixture.compact, &keys, head),
        Err(StoreError::Invalid(
            "request projection rebuild requires writer transaction"
        ))
    ));
    assert!(
        request_index_rows(&fixture.compact, SOURCE_A, "rebuild-session").is_empty(),
        "autocommit rebuild must not mutate projection rows"
    );
    rebuild_request_projection_in_writer(&fixture.compact, &keys, head).unwrap();
    assert_eq!(
        request_index_rows(&fixture.compact, SOURCE_A, "other-session"),
        other_before
    );
    let page = query_pending_requests(
        &fixture.compact,
        &request_query(Some(SOURCE_A), None, None, 10),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        page,
        fixture
            .v1
            .query_pending_requests(&request_query(Some(SOURCE_A), None, None, 10), None)
            .unwrap()
            .unwrap()
    );
    assert!(
        page.pending
            .iter()
            .any(|row| row.event_id == "rebuild-request")
    );
    assert!(
        page.pending
            .iter()
            .any(|row| row.event_id == "other-request")
    );
}

#[test]
fn v2_c08_rebuild_is_atomic_and_monotonic() {
    let mut fixture = PairFixture::open("rebuild-atomic");
    let request_a = "a".repeat(64);
    let request_b = "b".repeat(64);
    let (first_sequence, _) = fixture.commit_source(
        SOURCE_A,
        vec![native_request(
            "rebuild-atomic-a",
            0,
            "alpha",
            None,
            Some("turn-a"),
            10,
            &request_a,
            NativeRequestKind::Approval,
            NativeRequestState::Requested,
        )],
    );
    fixture.commit_source(
        SOURCE_A,
        vec![native_request(
            "rebuild-atomic-b",
            0,
            "beta",
            None,
            Some("turn-b"),
            20,
            &request_b,
            NativeRequestKind::UserInput,
            NativeRequestState::Requested,
        )],
    );

    // Simulate retention/backfill having removed alpha's stale projection row.
    // Rebuilding alpha at sequence 1 would insert it, then beta must reject
    // that older watermark because beta's interval starts at sequence 2.
    fixture
        .compact
        .execute(
            "DELETE FROM agenturm_request_index WHERE source_id = ?1 AND session_id = 'alpha'",
            [SOURCE_A],
        )
        .unwrap();
    let alpha_before = request_index_rows(&fixture.compact, SOURCE_A, "alpha");
    let beta_before = request_index_rows(&fixture.compact, SOURCE_A, "beta");
    assert!(alpha_before.is_empty());
    assert_eq!(beta_before.len(), 1);
    assert!(beta_before[0].3 > first_sequence);

    fixture
        .compact
        .execute_batch("BEGIN IMMEDIATE")
        .expect("begin writer transaction");
    let error = rebuild_request_projection(
        &fixture.compact,
        &[
            (SOURCE_A.to_owned(), "alpha".to_owned()),
            (SOURCE_A.to_owned(), "beta".to_owned()),
        ],
        first_sequence,
    )
    .expect_err("later key's future interval rejects stale rebuild watermark");
    assert!(matches!(
        error,
        StoreError::Invalid("request projection watermark precedes retained intervals")
    ));
    assert_eq!(
        request_index_rows(&fixture.compact, SOURCE_A, "alpha"),
        alpha_before,
        "the savepoint must roll back alpha's earlier insert"
    );
    assert_eq!(
        request_index_rows(&fixture.compact, SOURCE_A, "beta"),
        beta_before,
        "the rejected later key remains unchanged"
    );
    fixture
        .compact
        .execute_batch("ROLLBACK")
        .expect("roll back writer transaction");
}

#[test]
fn v2_c08_cursor() {
    let mut fixture = PairFixture::open("cursor");
    let request_id = "5".repeat(64);
    let request_b = "6".repeat(64);
    fixture.commit_source(
        SOURCE_A,
        vec![
            native_request(
                "cursor-request-a",
                0,
                "cursor-session",
                None,
                Some("turn-a"),
                100,
                &request_id,
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
            native_request(
                "cursor-request-b",
                0,
                "cursor-session",
                None,
                Some("turn-b"),
                200,
                &request_b,
                NativeRequestKind::UserInput,
                NativeRequestState::Requested,
            ),
        ],
    );
    let first_query = request_query(Some(SOURCE_A), None, None, 1);
    let first = query_pending_requests(&fixture.compact, &first_query, None)
        .unwrap()
        .unwrap();
    assert_eq!(first.pending.len(), 1);
    assert!(first.next.is_some());
    let cursor = first.next.clone().unwrap();

    // Cursor snapshot mismatch is rejected before reading rows.
    let mismatched = crate::request_index_page::RequestQuery {
        snapshot_id: Some(ReadSnapshot::new(999, None)),
        after: Some(first.next.clone().unwrap()),
        ..first_query.clone()
    };
    assert_eq!(
        error_text(query_pending_requests(&fixture.compact, &mismatched, None)),
        "invalid observation batch: request cursor snapshot mismatch"
    );

    // A cursor is bound to the compact history identity and scope.
    let mut other = PairFixture::open("cursor-other");
    other.commit_source(
        SOURCE_A,
        vec![
            native_request(
                "cursor-request-a",
                0,
                "cursor-session",
                None,
                Some("turn-a"),
                100,
                &request_id,
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
            native_request(
                "cursor-request-b",
                0,
                "cursor-session",
                None,
                Some("turn-b"),
                200,
                &request_b,
                NativeRequestKind::UserInput,
                NativeRequestState::Requested,
            ),
        ],
    );
    let foreign = crate::request_index_page::RequestQuery {
        after: Some(first.next.clone().unwrap()),
        snapshot_id: Some(first.snapshot_id),
        ..first_query.clone()
    };
    assert!(matches!(
        query_pending_requests(&other.compact, &foreign, None),
        Err(StoreError::Invalid("request cursor scope mismatch"))
    ));

    // Readiness/coverage state returns None rather than partial results.
    fixture
        .compact
        .execute(
            "UPDATE agenturm_request_index_state SET ready = 0 WHERE singleton = 1",
            [],
        )
        .unwrap();
    assert!(
        query_pending_requests(&fixture.compact, &first_query, None)
            .unwrap()
            .is_none()
    );
    fixture
        .compact
        .execute(
            "UPDATE agenturm_request_index_state SET ready = 1, ready_from = ?1
             WHERE singleton = 1",
            [
                v2_admission::resolve_compact_snapshot(&fixture.compact, None)
                    .unwrap()
                    .1
                    + 1,
            ],
        )
        .unwrap();
    assert!(
        query_pending_requests(&fixture.compact, &first_query, None)
            .unwrap()
            .is_none()
    );
    fixture
        .compact
        .execute(
            "UPDATE agenturm_request_index_state SET ready = 1, ready_from = 0
             WHERE singleton = 1",
            [],
        )
        .unwrap();

    // Renewing the read incarnation makes an old cursor stale.
    fixture
        .compact
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('read_incarnation', 'fedcba9876543210fedcba9876543210')",
            [],
        )
        .unwrap();
    assert!(matches!(
        query_pending_requests(
            &fixture.compact,
            &crate::request_index_page::RequestQuery {
                after: Some(cursor),
                snapshot_id: Some(first.snapshot_id),
                ..first_query
            },
            None
        ),
        Err(StoreError::SnapshotReplaced)
    ));

    // A compact store without an initialized history identity fails closed.
    let scratch = Scratch::new("missing-identity");
    let raw = Connection::open(scratch.compact_db()).unwrap();
    raw.pragma_update(None, "foreign_keys", "ON").unwrap();
    v2_admission::create_schema(&raw).unwrap();
    v2_admission::validate_schema(&raw).unwrap();
    v2_indexes::install_indexes(&raw).unwrap();
    v2_indexes::validate_indexes(&raw).unwrap();
    let sqlite_error = query_pending_requests(&raw, &request_query(None, None, None, 1), None);
    assert!(matches!(
        sqlite_error,
        Err(StoreError::Invalid("history identity is unavailable"))
    ));
}

#[test]
fn v2_c08_corrupt_request() {
    let mut fixture = PairFixture::open("corrupt-request");
    fixture.commit_source(
        SOURCE_A,
        vec![native_request(
            "corrupt-request",
            0,
            "corrupt-session",
            None,
            Some("turn"),
            100,
            &"7".repeat(64),
            NativeRequestKind::Approval,
            NativeRequestState::Requested,
        )],
    );
    fixture
        .compact
        .execute(
            "UPDATE agenturm_request_index SET kind = 'unexpected' WHERE event_id = 'corrupt-request'",
            [],
        )
        .unwrap_err();
    fixture
        .compact
        .execute(
            "UPDATE agenturm_request_index SET source_id = 'bad source' WHERE event_id = 'corrupt-request'",
            [],
        )
        .unwrap();
    assert!(matches!(
        query_pending_requests(
            &fixture.compact,
            &request_query(Some(SOURCE_A), None, None, 10),
            None
        ),
        Ok(Some(page)) if page.pending.is_empty()
    ));
    // The corrupt source row is not returned under an authorized filter.
    assert!(matches!(
        query_pending_requests(&fixture.compact, &request_query(None, None, None, 10), None),
        Err(StoreError::Invalid("invalid retained request source"))
    ));
}

#[test]
fn v2_c08_plans() {
    let mut fixture = PairFixture::open("plans");
    fixture.commit_source(
        SOURCE_A,
        vec![
            activity("plan-activity", "plan-session", 100),
            lifecycle(
                "plan-life",
                0,
                "plan-session",
                None,
                Some("turn-one"),
                110,
                "running",
                None,
            ),
            lifecycle(
                "plan-worker",
                0,
                "plan-session",
                Some("worker-one"),
                Some("turn-one"),
                120,
                "failed",
                Some("boom"),
            ),
            relationship(
                "plan-rel",
                "plan-session",
                130,
                "parent-plan",
                RelationshipKind::Delegated,
            ),
            source_gap("plan-gap", 140),
            native_request(
                "plan-request",
                0,
                "plan-session",
                None,
                Some("turn-req"),
                150,
                &"9".repeat(64),
                NativeRequestKind::Approval,
                NativeRequestState::Requested,
            ),
        ],
    );
    let source_key: i64 = fixture
        .compact
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id = ?1",
            [SOURCE_A.as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    let session_key: i64 = fixture
        .compact
        .query_row(
            "SELECT session_key FROM agenturm_v2_session_keys WHERE session_id = ?1",
            [b"plan-session".as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    let watermark = compact_head(&fixture.compact);
    let explain = |sql: &str, args: Vec<rusqlite::types::Value>| -> String {
        let mut statement = fixture
            .compact
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let rows = statement
            .query_map(rusqlite::params_from_iter(args.iter()), |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        rows.join("\n")
    };
    let summary_plan = explain(
        super::CURRENT_SUMMARY_SQL,
        vec![
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Integer(16),
        ],
    );
    assert!(
        summary_plan.contains("agenturm_session_summaries_by_activity"),
        "{summary_plan}"
    );
    assert!(!summary_plan.contains("TEMP B-TREE"), "{summary_plan}");
    let top_plan = explain(
        super::MAIN_LIFECYCLE_MAX_SEQUENCE_SQL,
        vec![
            rusqlite::types::Value::Integer(session_key),
            rusqlite::types::Value::Integer(source_key),
            rusqlite::types::Value::Integer(watermark),
            rusqlite::types::Value::Integer(0),
            rusqlite::types::Value::Text(SOURCE_A.into()),
        ],
    );
    assert!(
        top_plan.contains("agenturm_session_facts_by_kind"),
        "{top_plan}"
    );
    assert!(!top_plan.contains("TEMP B-TREE"), "{top_plan}");
    let top_rows_plan = explain(
        super::MAIN_LIFECYCLE_TOP_ROWS_SQL,
        vec![
            rusqlite::types::Value::Integer(session_key),
            rusqlite::types::Value::Integer(source_key),
            rusqlite::types::Value::Integer(watermark),
            rusqlite::types::Value::Integer(0),
            rusqlite::types::Value::Text(SOURCE_A.into()),
            rusqlite::types::Value::Integer(1),
        ],
    );
    assert!(
        top_rows_plan.contains("agenturm_session_facts_by_kind"),
        "{top_rows_plan}"
    );
    assert!(!top_rows_plan.contains("TEMP B-TREE"), "{top_rows_plan}");
    let candidates_plan = explain(
        super::MAIN_LIFECYCLE_CANDIDATES_SQL,
        vec![
            rusqlite::types::Value::Integer(session_key),
            rusqlite::types::Value::Integer(source_key),
            rusqlite::types::Value::Integer(watermark),
            rusqlite::types::Value::Integer(0),
            rusqlite::types::Value::Text(SOURCE_A.into()),
            rusqlite::types::Value::Text("turn-one".into()),
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Integer(1),
        ],
    );
    assert!(
        candidates_plan.contains("agenturm_session_facts_by_kind"),
        "{candidates_plan}"
    );
    let relationship_plan = explain(
        super::RELATIONSHIP_SQL,
        vec![
            rusqlite::types::Value::Integer(session_key),
            rusqlite::types::Value::Integer(source_key),
            rusqlite::types::Value::Integer(watermark),
            rusqlite::types::Value::Text(SOURCE_A.into()),
            rusqlite::types::Value::Text("turn-one".into()),
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Integer(1),
        ],
    );
    assert!(
        relationship_plan.contains("agenturm_session_facts_by_kind"),
        "{relationship_plan}"
    );
    let worker_plan = explain(
        super::WORKER_LIFECYCLE_SQL,
        vec![
            rusqlite::types::Value::Integer(session_key),
            rusqlite::types::Value::Integer(source_key),
            rusqlite::types::Value::Integer(watermark),
            rusqlite::types::Value::Integer(0),
            rusqlite::types::Value::Text(SOURCE_A.into()),
        ],
    );
    assert!(
        worker_plan.contains("agenturm_worker_lifecycles_by_session"),
        "{worker_plan}"
    );
    let gap_plan = explain(
        crate::v2_indexes::SOURCE_GAP_SQL,
        vec![
            rusqlite::types::Value::Integer(source_key),
            rusqlite::types::Value::Integer(watermark),
        ],
    );
    assert!(gap_plan.contains("agenturm_source_gaps"), "{gap_plan}");
    let request_plan = explain(
        crate::v2_attention::REQUEST_INDEX_ROWS_SQL,
        vec![
            rusqlite::types::Value::Integer(watermark),
            rusqlite::types::Value::Text(SOURCE_A.into()),
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Integer(16),
            rusqlite::types::Value::Null,
        ],
    );
    assert!(
        request_plan.contains("agenturm_request_index_by_age"),
        "{request_plan}"
    );
    assert!(!request_plan.contains("TEMP B-TREE"), "{request_plan}");

    let historical_probe_plan = explain(
        super::HISTORICAL_SCAN_PROBE_SQL,
        vec![rusqlite::types::Value::Integer(
            (super::HISTORICAL_SCAN_BUDGET + 1) as i64,
        )],
    );
    assert!(
        historical_probe_plan.contains("agenturm_observations_by_session"),
        "{historical_probe_plan}"
    );
    assert!(
        !historical_probe_plan.contains("TEMP B-TREE"),
        "{historical_probe_plan}"
    );
    let pinned_probe_plan = explain(
        super::HISTORICAL_PINNED_SCAN_PROBE_SQL,
        vec![
            rusqlite::types::Value::Integer(source_key),
            rusqlite::types::Value::Integer(session_key),
            rusqlite::types::Value::Integer(2),
        ],
    );
    assert!(
        pinned_probe_plan.contains("agenturm_observations_by_session"),
        "{pinned_probe_plan}"
    );
    assert!(
        !pinned_probe_plan.contains("TEMP B-TREE"),
        "{pinned_probe_plan}"
    );

    // The public reads execute in bounded index work on a populated page.
    let page = query_sessions(&fixture.compact, &SessionQuery::latest(7)).unwrap();
    assert_eq!(page.sessions.len(), 1);
    println!(
        "v2_c08_plans summary={summary_plan}\ntop={top_plan}\nworker={worker_plan}\ngap={gap_plan}\nrequest={request_plan}\nhistorical_probe={historical_probe_plan}\npinned_probe={pinned_probe_plan}"
    );
}
