//! Synthetic, deterministic stores for the V2 logical-equivalence oracle.

use super::oracle::{
    EquivalencePlan, ObservationScopePlan, ProjectionScopePlan, RequestScopePlan, SessionScopePlan,
    TurnScopePlan, UsageScopePlan, WorkerSessionScopePlan, WorkerTurnScopePlan,
};
use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use agenturm_kernel::permission::{
    PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
};
use agenturm_kernel::retained_history::HistoryProjection;
use agenturm_kernel::{ExtensionId, RelationshipKind};
use agenturm_store::{
    CommitOutcome, ObservationBatch, ObservationIdentity, ObservationKind, Store,
    StoredObservation, StoredScope,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SOURCE_A: &str = "fixture.storage-a";
pub const SOURCE_B: &str = "fixture.storage-b";
pub const GENERIC_SESSIONS: usize = 10;
pub const BASE_TIME_NS: u64 = 1_700_000_000_000_000_000;
pub const DAY_NS: u64 = 86_400_000_000_000;
pub const USAGE_END_NS: u64 = BASE_TIME_NS + 3 * DAY_NS;
pub const CORR_SESSION: &str = "session-corr";
pub const LATE_SESSION: &str = "session-late";
pub const SCOPE_SESSION: &str = "session-00";
pub const SCOPE_TURN: &str = "turn-scope";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundaryMode {
    Coarse,
    Fine,
}

pub fn source_a() -> ExtensionId {
    ExtensionId::parse(SOURCE_A).expect("synthetic source ID")
}

pub fn source_b() -> ExtensionId {
    ExtensionId::parse(SOURCE_B).expect("synthetic source ID")
}

pub fn all_sources() -> BTreeSet<ExtensionId> {
    [source_a(), source_b()].into_iter().collect()
}

pub fn session_name(index: usize) -> String {
    format!("session-{index:02}")
}

pub fn request_id(source_index: usize, index: usize) -> String {
    format!("{:064x}", source_index * 10_000 + index + 1)
}

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let base = Path::new("/tmp/opencode/agenturm-v2-a03-tests");
        fs::create_dir_all(base).expect("create approved temporary root");
        let mut attempt = 0usize;
        loop {
            let path = base.join(format!(
                "{label}-{}-{nonce}-{}-{attempt}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => attempt += 1,
                Err(error) => panic!("create synthetic store directory failed: {error}"),
            }
        }
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub struct StorePair {
    pub left: Store,
    pub right: Store,
    pub left_root: PathBuf,
    pub right_root: PathBuf,
    _root: TempRoot,
}

impl StorePair {
    pub fn open(label: &str) -> Self {
        let root = TempRoot::new(label);
        let left_root = root.path.join("left");
        let right_root = root.path.join("right");
        fs::create_dir_all(&left_root).expect("create left synthetic root");
        fs::create_dir_all(&right_root).expect("create right synthetic root");
        let left = Store::open(left_root.join("history.sqlite")).expect("open left store");
        let right = Store::open(right_root.join("history.sqlite")).expect("open right store");
        Self {
            left,
            right,
            left_root,
            right_root,
            _root: root,
        }
    }

    pub fn left_cursor_root(&self) -> String {
        self.left_root.to_string_lossy().into_owned()
    }

    pub fn right_cursor_root(&self) -> String {
        self.right_root.to_string_lossy().into_owned()
    }

    pub fn load_left(&mut self, mode: BoundaryMode) -> Vec<ObservationBatch> {
        let root = self.left_cursor_root();
        load_full(&mut self.left, mode, &root)
    }

    pub fn load_right(&mut self, mode: BoundaryMode) -> Vec<ObservationBatch> {
        let root = self.right_cursor_root();
        load_full(&mut self.right, mode, &root)
    }

    pub fn phase1_left(&mut self, mode: BoundaryMode) -> Vec<ObservationBatch> {
        let root = self.left_cursor_root();
        commit_phase1(&mut self.left, mode, &root)
    }

    pub fn phase1_right(&mut self, mode: BoundaryMode) -> Vec<ObservationBatch> {
        let root = self.right_cursor_root();
        commit_phase1(&mut self.right, mode, &root)
    }

    pub fn phase2_left(&mut self, mode: BoundaryMode) -> Vec<ObservationBatch> {
        let root = self.left_cursor_root();
        commit_phase2(&mut self.left, mode, &root)
    }

    pub fn phase2_right(&mut self, mode: BoundaryMode) -> Vec<ObservationBatch> {
        let root = self.right_cursor_root();
        commit_phase2(&mut self.right, mode, &root)
    }
}

struct EventInput<'a> {
    event_id: &'a str,
    session: &'a str,
    observed_at_unix_ns: u64,
    kind: ObservationKind,
    revision: u32,
    worker: Option<&'a str>,
    turn: Option<&'a str>,
    operation: Option<&'a str>,
}

impl<'a> EventInput<'a> {
    fn new(
        event_id: &'a str,
        session: &'a str,
        observed_at_unix_ns: u64,
        kind: ObservationKind,
    ) -> Self {
        Self {
            event_id,
            session,
            observed_at_unix_ns,
            kind,
            revision: 0,
            worker: None,
            turn: None,
            operation: None,
        }
    }

    fn revision(mut self, revision: u32) -> Self {
        self.revision = revision;
        self
    }

    fn worker(mut self, worker: Option<&'a str>) -> Self {
        self.worker = worker;
        self
    }

    fn turn(mut self, turn: Option<&'a str>) -> Self {
        self.turn = turn;
        self
    }

    fn operation(mut self, operation: Option<&'a str>) -> Self {
        self.operation = operation;
        self
    }
}

fn event(input: EventInput<'_>) -> StoredObservation {
    StoredObservation {
        event_id: input.event_id.into(),
        revision: input.revision,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(input.session.into()),
            worker_id: input.worker.map(str::to_owned),
            turn_id: input.turn.map(str::to_owned),
            operation_id: input.operation.map(str::to_owned),
        },
        observed_at_unix_ns: input.observed_at_unix_ns,
        kind: input.kind,
    }
}

fn generic_events(source_index: usize) -> Vec<StoredObservation> {
    let mut events = Vec::new();
    for session_index in 0..GENERIC_SESSIONS {
        let session = session_name(session_index);
        let at = BASE_TIME_NS + (session_index as u64) * 1_000;
        let prefix = format!("fixture-event-s{source_index}-s{session_index:02}");
        events.push(event(
            EventInput::new(
                &format!("{prefix}-activity"),
                &session,
                at + 10,
                ObservationKind::Activity {
                    category: "work".into(),
                },
            )
            .revision(0)
            .worker(None)
            .turn(None)
            .operation(None),
        ));
        events.push(event(
            EventInput::new(
                &format!("{prefix}-lifecycle"),
                &session,
                at + 20,
                ObservationKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            )
            .revision(0)
            .worker(None)
            .turn(Some(format!("turn-main-{session_index:02}").as_str()))
            .operation(None),
        ));
        let input = (session_index as u64 + 1) * 10;
        let output = session_index as u64 + 1;
        events.push(event(
            EventInput::new(
                &format!("{prefix}-usage"),
                &session,
                BASE_TIME_NS + DAY_NS + (session_index as u64) * 1_000,
                ObservationKind::Usage {
                    input_tokens: Some(input),
                    output_tokens: Some(output),
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    total_tokens: Some(input + output),
                },
            )
            .revision(0)
            .worker(None)
            .turn(None)
            .operation(None),
        ));
        events.push(event(
            EventInput::new(
                &format!("{prefix}-request"),
                &session,
                at + 40,
                ObservationKind::NativeRequest(NativeRequest {
                    request_id: request_id(source_index, session_index),
                    request_kind: NativeRequestKind::Approval,
                    state: NativeRequestState::Requested,
                }),
            )
            .revision(0)
            .worker(None)
            .turn(Some(format!("turn-req-{session_index:02}").as_str()))
            .operation(None),
        ));
        events.push(event(
            EventInput::new(
                &format!("{prefix}-tool"),
                &session,
                at + 50,
                ObservationKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                    operation: None,
                },
            )
            .revision(0)
            .worker(None)
            .turn(Some(format!("turn-work-{session_index:02}").as_str()))
            .operation(None),
        ));
        if session_index.is_multiple_of(2) {
            events.push(event(
                EventInput::new(
                    &format!("{prefix}-message"),
                    &session,
                    at + 60,
                    ObservationKind::Message {
                        role: "user".into(),
                    },
                )
                .revision(0)
                .worker(None)
                .turn(Some(format!("turn-main-{session_index:02}").as_str()))
                .operation(None),
            ));
        }
    }

    // Exact worker scope in the first generic session: main/workerless,
    // worker-a, and worker-b rows share the turn without leaking into each other.
    let scope_at = BASE_TIME_NS + 20_000;
    let scope_prefix = format!("fixture-event-s{source_index}-scope");
    events.push(event(
        EventInput::new(
            &format!("{scope_prefix}-main-activity"),
            SCOPE_SESSION,
            scope_at + 10,
            ObservationKind::Activity {
                category: "scope-main".into(),
            },
        )
        .revision(0)
        .worker(None)
        .turn(Some(SCOPE_TURN))
        .operation(None),
    ));
    events.push(event(
        EventInput::new(
            &format!("{scope_prefix}-worker-a-activity"),
            SCOPE_SESSION,
            scope_at + 30,
            ObservationKind::Activity {
                category: "scope-worker-a".into(),
            },
        )
        .revision(0)
        .worker(Some("worker-a"))
        .turn(Some(SCOPE_TURN))
        .operation(None),
    ));
    events.push(event(
        EventInput::new(
            &format!("{scope_prefix}-worker-a-tool"),
            SCOPE_SESSION,
            scope_at + 40,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "succeeded".into(),
                operation: None,
            },
        )
        .revision(0)
        .worker(Some("worker-a"))
        .turn(Some(SCOPE_TURN))
        .operation(Some("op-worker-a")),
    ));
    events.push(event(
        EventInput::new(
            &format!("{scope_prefix}-worker-a-lifecycle"),
            SCOPE_SESSION,
            scope_at + 50,
            ObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: None,
            },
        )
        .revision(0)
        .worker(Some("worker-a"))
        .turn(Some(SCOPE_TURN))
        .operation(None),
    ));
    events.push(event(
        EventInput::new(
            &format!("{scope_prefix}-worker-b-activity"),
            SCOPE_SESSION,
            scope_at + 60,
            ObservationKind::Activity {
                category: "scope-worker-b".into(),
            },
        )
        .revision(0)
        .worker(Some("worker-b"))
        .turn(Some(SCOPE_TURN))
        .operation(None),
    ));
    events.push(event(
        EventInput::new(
            &format!("{scope_prefix}-worker-b-lifecycle"),
            SCOPE_SESSION,
            scope_at + 70,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        )
        .revision(0)
        .worker(Some("worker-b"))
        .turn(Some(SCOPE_TURN))
        .operation(None),
    ));

    // Session 1's typed request is closed by an exact permission decision.
    events.push(event(
        EventInput::new(
            &format!("fixture-event-s{source_index}-s01-close"),
            "session-01",
            BASE_TIME_NS + 1_000 + 45,
            ObservationKind::PermissionDecision(PermissionDecision {
                request_id: Some(request_id(source_index, 1)),
                decision: PermissionDecisionKind::Allowed,
                capability: "shell".into(),
                target: "command".into(),
                scope: PermissionScope::Session,
                origin: PermissionOrigin::User,
            }),
        )
        .revision(0)
        .worker(None)
        .turn(Some("turn-req-01"))
        .operation(None),
    ));

    // Legacy pause pending request, plus a relationship used by roster/projection reads.
    events.push(event(
        EventInput::new(
            &format!("fixture-event-s{source_index}-s06-pause"),
            "session-06",
            BASE_TIME_NS + 6_000 + 90,
            ObservationKind::Lifecycle {
                state: "paused".into(),
                reason_code: Some("codex_approval_request".into()),
            },
        )
        .revision(0)
        .worker(None)
        .turn(Some("turn-main-06"))
        .operation(None),
    ));
    events.push(event(
        EventInput::new(
            &format!("fixture-event-s{source_index}-s02-relationship"),
            "session-02",
            BASE_TIME_NS + 2_000 + 90,
            ObservationKind::Relationship {
                relationship_kind: RelationshipKind::Delegated,
                parent_session_id: "parent-session".into(),
            },
        )
        .revision(0)
        .worker(None)
        .turn(None)
        .operation(None),
    ));

    // Pre-correction lifecycle fact; phase 2 appends revision 1.
    events.push(event(
        EventInput::new(
            &format!("fixture-event-s{source_index}-corr"),
            CORR_SESSION,
            BASE_TIME_NS + 5_000,
            ObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: None,
            },
        )
        .revision(0)
        .worker(None)
        .turn(Some("turn-corr"))
        .operation(None),
    ));
    events
}

fn late_events(source_index: usize) -> Vec<StoredObservation> {
    let at = BASE_TIME_NS + 70_000 + (source_index as u64) * 10;
    vec![
        event(
            EventInput::new(
                &format!("fixture-event-s{source_index}-corr"),
                CORR_SESSION,
                BASE_TIME_NS + 60_000,
                ObservationKind::Lifecycle {
                    state: "failed".into(),
                    reason_code: Some("boom".into()),
                },
            )
            .revision(1)
            .worker(None)
            .turn(Some("turn-corr"))
            .operation(None),
        ),
        event(
            EventInput::new(
                &format!("fixture-event-s{source_index}-late-activity"),
                LATE_SESSION,
                at,
                ObservationKind::Activity {
                    category: "late-work".into(),
                },
            )
            .revision(0)
            .worker(None)
            .turn(None)
            .operation(None),
        ),
        event(
            EventInput::new(
                &format!("fixture-event-s{source_index}-late-usage"),
                LATE_SESSION,
                BASE_TIME_NS + DAY_NS + 70_000 + (source_index as u64) * 10,
                ObservationKind::Usage {
                    input_tokens: Some(7),
                    output_tokens: Some(3),
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    total_tokens: Some(10),
                },
            )
            .revision(0)
            .worker(None)
            .turn(None)
            .operation(None),
        ),
        event(
            EventInput::new(
                &format!("fixture-event-s{source_index}-late-request"),
                LATE_SESSION,
                at + 5,
                ObservationKind::NativeRequest(NativeRequest {
                    request_id: request_id(source_index, 9_000),
                    request_kind: NativeRequestKind::UserInput,
                    state: NativeRequestState::Requested,
                }),
            )
            .revision(0)
            .worker(None)
            .turn(Some("turn-late"))
            .operation(None),
        ),
    ]
}

fn split_source_events(
    events: Vec<StoredObservation>,
    mode: BoundaryMode,
) -> [Vec<StoredObservation>; 2] {
    let mut totals = BTreeMap::<String, usize>::new();
    for event in &events {
        *totals
            .entry(event.identity.session_id.clone().unwrap_or_default())
            .or_default() += 1;
    }
    let mut seen = BTreeMap::<String, usize>::new();
    let mut buckets: [Vec<StoredObservation>; 2] = std::array::from_fn(|_| Vec::new());
    for event in events {
        let session = event.identity.session_id.clone().unwrap_or_default();
        let index = seen.entry(session.clone()).or_default();
        let current = *index;
        *index += 1;
        let total = totals[&session];
        let bucket = if total == 1 {
            1
        } else {
            match mode {
                BoundaryMode::Coarse => usize::from(!current.is_multiple_of(2)),
                BoundaryMode::Fine => usize::from(current.is_multiple_of(2)),
            }
        };
        buckets[bucket].push(event);
    }
    assert!(!buckets[0].is_empty());
    assert!(!buckets[1].is_empty());
    buckets
}

fn commit_source_events(
    store: &mut Store,
    source: &str,
    events: Vec<StoredObservation>,
    expected: Option<String>,
    final_cursor: String,
    mode: BoundaryMode,
    batches: &mut Vec<ObservationBatch>,
) -> String {
    let buckets = split_source_events(events, mode);
    let mut cursor = expected;
    for (index, bucket) in buckets.into_iter().enumerate() {
        let final_bucket = index == 1;
        let next = if final_bucket {
            final_cursor.clone()
        } else {
            format!("{final_cursor}#chunk-{index}")
        };
        let count = bucket.len();
        let batch =
            ObservationBatch::new_deterministic(source, cursor.clone(), next.clone(), bucket)
                .expect("valid synthetic observation batch");
        let outcome = store.commit_batch(&batch).expect("commit synthetic batch");
        assert_eq!(outcome, CommitOutcome::Committed { inserted: count });
        batches.push(batch);
        cursor = Some(next);
    }
    cursor.expect("source cursor advanced")
}

pub fn commit_empty_boundary(
    store: &mut Store,
    source: &str,
    _cursor_root: &str,
) -> ObservationBatch {
    let cursor = store
        .source_cursor(source)
        .expect("read source cursor")
        .expect("final source cursor");
    let batch =
        ObservationBatch::new_deterministic(source, Some(cursor.clone()), cursor, Vec::new())
            .expect("valid empty boundary batch");
    assert_eq!(
        store.commit_batch(&batch).expect("commit empty boundary"),
        CommitOutcome::Committed { inserted: 0 }
    );
    batch
}

pub fn commit_phase1(
    store: &mut Store,
    mode: BoundaryMode,
    cursor_root: &str,
) -> Vec<ObservationBatch> {
    let mut batches = Vec::new();
    for (source_index, source) in [SOURCE_A, SOURCE_B].into_iter().enumerate() {
        let final_cursor = format!("{cursor_root}/phase1/{source}");
        commit_source_events(
            store,
            source,
            generic_events(source_index),
            None,
            final_cursor,
            mode,
            &mut batches,
        );
    }
    batches
}

pub fn commit_phase2(
    store: &mut Store,
    mode: BoundaryMode,
    cursor_root: &str,
) -> Vec<ObservationBatch> {
    let mut batches = Vec::new();
    for (source_index, source) in [SOURCE_A, SOURCE_B].into_iter().enumerate() {
        let expected = store
            .source_cursor(source)
            .expect("read source cursor")
            .expect("phase 1 cursor exists");
        let final_cursor = format!("{cursor_root}/phase2/{source}");
        commit_source_events(
            store,
            source,
            late_events(source_index),
            Some(expected),
            final_cursor,
            mode,
            &mut batches,
        );
    }
    if mode == BoundaryMode::Fine {
        batches.push(commit_empty_boundary(store, SOURCE_A, cursor_root));
    }
    batches
}

pub fn load_full(
    store: &mut Store,
    mode: BoundaryMode,
    cursor_root: &str,
) -> Vec<ObservationBatch> {
    let mut batches = commit_phase1(store, mode, cursor_root);
    batches.extend(commit_phase2(store, mode, cursor_root));
    batches
}

pub fn default_plan() -> EquivalencePlan {
    let limits = vec![1, 7, 64];
    EquivalencePlan {
        limits: limits.clone(),
        include_roster_preview: true,
        observations: vec![
            ObservationScopePlan {
                harness_id: None,
                session_id: None,
                allowed_sources: None,
            },
            ObservationScopePlan {
                harness_id: Some(SOURCE_A.into()),
                session_id: None,
                allowed_sources: None,
            },
            ObservationScopePlan {
                harness_id: Some(SOURCE_B.into()),
                session_id: None,
                allowed_sources: None,
            },
            ObservationScopePlan {
                harness_id: Some(SOURCE_A.into()),
                session_id: Some(SCOPE_SESSION.into()),
                allowed_sources: None,
            },
            ObservationScopePlan {
                harness_id: None,
                session_id: None,
                allowed_sources: Some(all_sources()),
            },
        ],
        sessions: vec![
            SessionScopePlan {
                harness_id: None,
                allowed_sources: None,
                include_roster: true,
            },
            SessionScopePlan {
                harness_id: Some(SOURCE_A.into()),
                allowed_sources: None,
                include_roster: true,
            },
            SessionScopePlan {
                harness_id: Some(SOURCE_B.into()),
                allowed_sources: None,
                include_roster: true,
            },
            SessionScopePlan {
                harness_id: None,
                allowed_sources: Some(all_sources()),
                include_roster: false,
            },
        ],
        worker_sessions: vec![
            WorkerSessionScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                worker_id: None,
            },
            WorkerSessionScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                worker_id: Some("worker-a".into()),
            },
            WorkerSessionScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                worker_id: Some("worker-b".into()),
            },
            WorkerSessionScopePlan {
                harness_id: SOURCE_B.into(),
                session_id: SCOPE_SESSION.into(),
                worker_id: None,
            },
        ],
        worker_turns: vec![
            WorkerTurnScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                turn_id: SCOPE_TURN.into(),
                worker_id: None,
            },
            WorkerTurnScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                turn_id: SCOPE_TURN.into(),
                worker_id: Some("worker-a".into()),
            },
            WorkerTurnScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                turn_id: SCOPE_TURN.into(),
                worker_id: Some("worker-b".into()),
            },
            WorkerTurnScopePlan {
                harness_id: SOURCE_B.into(),
                session_id: SCOPE_SESSION.into(),
                turn_id: SCOPE_TURN.into(),
                worker_id: None,
            },
        ],
        turns: vec![
            TurnScopePlan {
                harness_id: SOURCE_A.into(),
                session_id: SCOPE_SESSION.into(),
                turn_id: SCOPE_TURN.into(),
            },
            TurnScopePlan {
                harness_id: SOURCE_B.into(),
                session_id: SCOPE_SESSION.into(),
                turn_id: SCOPE_TURN.into(),
            },
        ],
        projections: vec![
            projection_scope(HistoryProjection::Activity, None, None, None, None, None),
            projection_scope(
                HistoryProjection::Traces { trace_id: None },
                None,
                None,
                None,
                None,
                None,
            ),
            projection_scope(
                HistoryProjection::Progress { trace_id: None },
                None,
                None,
                None,
                None,
                None,
            ),
            projection_scope(
                HistoryProjection::Mcp { query: None },
                None,
                None,
                None,
                None,
                None,
            ),
            projection_scope(HistoryProjection::Usage, None, None, None, None, None),
            projection_scope(
                HistoryProjection::Relationships,
                None,
                None,
                None,
                None,
                None,
            ),
            projection_scope(
                HistoryProjection::WorkflowAlerts,
                None,
                None,
                None,
                None,
                None,
            ),
            projection_scope(
                HistoryProjection::RequestTransitions,
                None,
                None,
                None,
                None,
                None,
            ),
            projection_scope(HistoryProjection::Permissions, None, None, None, None, None),
            projection_scope(HistoryProjection::WorkLog, None, None, None, None, None),
            projection_scope(
                HistoryProjection::WorkLog,
                Some(SOURCE_A.into()),
                Some(SCOPE_SESSION.into()),
                Some(SCOPE_TURN.into()),
                Some(None),
                Some(all_sources()),
            ),
            projection_scope(
                HistoryProjection::WorkLog,
                Some(SOURCE_A.into()),
                Some(SCOPE_SESSION.into()),
                Some(SCOPE_TURN.into()),
                Some(Some("worker-a".into())),
                Some(all_sources()),
            ),
        ],
        usage: vec![
            UsageScopePlan {
                source_id: None,
                session_id: None,
                allowed_sources: None,
                end_unix_ns: USAGE_END_NS,
            },
            UsageScopePlan {
                source_id: Some(source_a()),
                session_id: None,
                allowed_sources: None,
                end_unix_ns: USAGE_END_NS,
            },
            UsageScopePlan {
                source_id: Some(source_b()),
                session_id: None,
                allowed_sources: None,
                end_unix_ns: USAGE_END_NS,
            },
            UsageScopePlan {
                source_id: Some(source_a()),
                session_id: Some(SCOPE_SESSION.into()),
                allowed_sources: None,
                end_unix_ns: USAGE_END_NS,
            },
            UsageScopePlan {
                source_id: None,
                session_id: None,
                allowed_sources: Some(all_sources()),
                end_unix_ns: USAGE_END_NS,
            },
        ],
        requests: vec![
            RequestScopePlan {
                source_id: None,
                session_id: None,
                allowed_sources: None,
            },
            RequestScopePlan {
                source_id: None,
                session_id: None,
                allowed_sources: Some(all_sources()),
            },
            RequestScopePlan {
                source_id: Some(source_a()),
                session_id: None,
                allowed_sources: None,
            },
            RequestScopePlan {
                source_id: Some(source_a()),
                session_id: Some(SCOPE_SESSION.into()),
                allowed_sources: None,
            },
        ],
    }
}

pub fn projection_scope(
    projection: HistoryProjection,
    harness_id: Option<String>,
    session_id: Option<String>,
    turn_id: Option<String>,
    worker_filter: Option<Option<String>>,
    allowed_sources: Option<BTreeSet<ExtensionId>>,
) -> ProjectionScopePlan {
    ProjectionScopePlan {
        projection,
        harness_id,
        session_id,
        turn_id,
        worker_filter,
        allowed_sources,
    }
}
