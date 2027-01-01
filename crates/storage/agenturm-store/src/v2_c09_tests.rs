//! C09 compact projection parity, access, correction, usage and sparse-page
//! contracts. Synthetic temporary fixtures only.

#![allow(clippy::too_many_arguments)]

use super::*;
use crate::content_grant::{CodexOperationSelection, ContentGrantScope, ContentKind};
use crate::eval_detail::{
    EvalDetailRecord, EvalFindingSelection, EvalResultDetail, EvalScoreDetail,
};
use crate::eval_outcome::{EvalOutcome, EvalQuery, SelectedEvalQuery};
use crate::linked_trace::{McpTraceQuery, StandaloneTraceQuery, TraceReviewQuery, TraceTurnQuery};
use crate::metric_history::{
    MetricHistoryPage, MetricHistoryQuery, MetricPointPosition, MetricSeriesKey,
};
use crate::usage_history::UsageHistoryQuery;
use crate::v2_admission;
use crate::v2_indexes;
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CommitOutcome, ObservationBatch, ObservationIdentity, ObservationKind as StoredKind,
    ObservationQuery, Store, StoreError, StoredObservation, StoredScope,
};
use agenturm_kernel::metric::{
    MetricData, MetricDescriptor, MetricExemplar, MetricKind, MetricNumber, MetricPoint,
    MetricSeries, MetricTemporality,
};
use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use agenturm_kernel::permission::{
    PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
};
use agenturm_kernel::retained_history::HistoryProjection;
use agenturm_kernel::telemetry_summary::{
    LogCost, LogTokenUsage, OtlpActivityLog, TraceSpanSummary,
};
use agenturm_kernel::{
    ExtensionId, FileEdit, McpMethod, ObservationKind, RelationshipKind, ReportedCost,
    SpanTokenUsage, TraceProgress, TraceSpan, TraceSpanIdentity, TraceStatus, WorkerLaunch,
    WorkerSpawn,
};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const DAY_NS: u64 = 86_400_000_000_000;
const HARNESS_A: &str = "harness.c09-alpha";
const HARNESS_B: &str = "harness.c09-beta";
const OTLP: &str = "otlp.c09-fixture";
const OTLP_METRIC: &str = "otlp.c09-metric";
const OTLP_DENIED: &str = "otlp.c09-denied";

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
        let base = Path::new("/tmp/opencode/agenturm-v2-c09-tests");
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
    install_projection_schema(&connection).expect("install C09 auxiliary projection tables");
    v2_admission::validate_schema(&connection).expect("C05 schema validates with C09 tables");
    v2_indexes::validate_indexes(&connection).expect("C06 indexes validate with C09 tables");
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
        let next_cursor = format!("c09-cursor-{}", self.next_request + 1);
        self.commit_source_with_cursor(source, next_cursor, observations)
    }

    fn commit_source_with_cursor(
        &mut self,
        source: &str,
        next_cursor: String,
        observations: Vec<StoredObservation>,
    ) -> (i64, usize) {
        self.next_request += 1;
        let sequence = i64::try_from(self.next_request).unwrap();
        let expected_cursor = self.cursors.get(source).cloned();
        let batch = ObservationBatch {
            request_id: format!("c09-request-{sequence}"),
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
                    sequence: compact_sequence,
                    inserted: compact_inserted,
                },
            ) => {
                assert_eq!(v1_inserted, compact_inserted, "admission parity");
                assert_eq!(sequence, compact_sequence.get(), "history sequence parity");
                (compact_sequence.get(), compact_inserted)
            }
            (CommitOutcome::Replay, AdmissionOutcome::Replay { sequence: seq }) => {
                assert_eq!(sequence, seq.get(), "replay sequence parity");
                (seq.get(), 0)
            }
            (left, right) => panic!("commit outcome mismatch: {left:?} vs {right:?}"),
        }
    }
}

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

fn usage_kind(input: Option<u64>, output: Option<u64>, total: Option<u64>) -> StoredKind {
    StoredKind::Usage {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: None,
        cache_write_tokens: None,
        total_tokens: total,
    }
}

fn trace_fixture(
    source: &str,
    trace: &str,
    span: &str,
    session: &str,
    worker: Option<&str>,
    turn: Option<&str>,
    target: Option<&str>,
    at: u64,
    status: TraceStatus,
    tokens: [Option<u64>; 6],
    cost: Option<(&str, u64)>,
    summary: Option<(bool, bool)>,
) -> Vec<StoredObservation> {
    let _ = source;
    let identities = TraceSpanIdentity {
        trace_id: trace.to_owned(),
        span_id: span.to_owned(),
    };
    let mut rows = vec![stored_row(
        &format!("otlp:{trace}:{span}"),
        0,
        Some(session),
        worker,
        turn,
        None,
        at,
        StoredKind::TraceSpan(TraceSpan {
            trace_id: trace.to_owned(),
            span_id: span.to_owned(),
            parent_span_id: None,
            target_source_id: target.map(str::to_owned),
            target_operation_id: None,
            started_at_unix_ns: at.saturating_sub(1).max(1),
            status,
        }),
    )];
    if let Some((agent_run, reported_error)) = summary {
        rows.push(stored_row(
            &format!("otlp:{trace}:{span}:summary"),
            0,
            Some(session),
            worker,
            turn,
            None,
            at,
            StoredKind::TraceSpanSummary(TraceSpanSummary {
                trace_id: trace.to_owned(),
                span_id: span.to_owned(),
                agent_run,
                reported_error,
            }),
        ));
    }
    if tokens.iter().any(Option::is_some) {
        rows.push(stored_row(
            &format!("otlp-usage:{trace}:{span}"),
            0,
            Some(session),
            worker,
            turn,
            None,
            at,
            StoredKind::SpanTokenUsage(SpanTokenUsage {
                span: identities.clone(),
                target_source_id: target.map(str::to_owned),
                input_tokens: tokens[0],
                output_tokens: tokens[1],
                cache_read_input_tokens: tokens[2],
                cache_write_input_tokens: tokens[3],
                reasoning_output_tokens: tokens[4],
                total_tokens: tokens[5],
            }),
        ));
    }
    if let Some((currency, nanounits)) = cost {
        rows.push(stored_row(
            &format!("otlp-cost:{trace}:{span}"),
            0,
            Some(session),
            worker,
            turn,
            None,
            at,
            StoredKind::ReportedCost(ReportedCost {
                currency: currency.to_owned(),
                nanounits,
                span: Some(identities),
                native_origin: None,
            }),
        ));
    }
    rows
}

// ---------------------------------------------------------------------------
// Mandatory C09 cases
// ---------------------------------------------------------------------------

#[test]
fn v2_c09_usage() {
    let mut fixture = PairFixture::open("usage");
    let end = 10 * DAY_NS + 100;
    let at = 10 * DAY_NS + 3;
    let trace_a = "3".repeat(32);
    let span_a = "3".repeat(16);
    let trace_b = "4".repeat(32);
    let span_b = "4".repeat(16);

    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &trace_a,
            &span_a,
            "common-session",
            Some("matching-worker"),
            Some("matching-turn"),
            Some(HARNESS_A),
            at,
            TraceStatus::Ok,
            [Some(0), Some(0), Some(5), None, None, None],
            Some(("USD", 500)),
            Some((false, true)),
        ),
    );
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &trace_b,
            &span_b,
            "other-session",
            Some("matching-worker"),
            Some("matching-turn"),
            Some(HARNESS_A),
            at + 1,
            TraceStatus::Ok,
            [Some(0), None, Some(5), None, None, None],
            Some(("EUR", 8)),
            Some((false, false)),
        ),
    );
    fixture.commit_source(
        OTLP,
        vec![stored_row(
            &format!("otlp-log:{}", "b".repeat(64)),
            0,
            Some("log-only"),
            None,
            None,
            None,
            at + 2,
            StoredKind::OtlpActivityLog(OtlpActivityLog {
                reported_error: true,
                target_source_id: Some(HARNESS_A.to_owned()),
                usage: Some(LogTokenUsage {
                    input_tokens: Some(7),
                    output_tokens: None,
                    cache_read_input_tokens: None,
                    cache_write_input_tokens: None,
                    reasoning_output_tokens: None,
                    total_tokens: None,
                }),
                cost: Some(LogCost {
                    currency: "USD".to_owned(),
                    nanounits: 0,
                }),
            }),
        )],
    );
    fixture.commit_source(
        HARNESS_A,
        vec![
            stored_row(
                "native-overlap",
                0,
                Some("common-session"),
                Some("matching-worker"),
                Some("matching-turn"),
                None,
                at,
                usage_kind(Some(10), Some(2), Some(12)),
            ),
            stored_row(
                "native-unclaimed",
                0,
                Some("other-session"),
                None,
                None,
                None,
                at + 1,
                usage_kind(Some(7), None, None),
            ),
            stored_row(
                "native-unknown",
                0,
                Some("unknown-session"),
                None,
                None,
                None,
                at + 2,
                usage_kind(None, Some(5), None),
            ),
            stored_row(
                "native-zero",
                0,
                Some("zero-session"),
                None,
                None,
                None,
                at + 3,
                usage_kind(Some(0), Some(0), Some(0)),
            ),
            stored_row(
                "native-day0",
                0,
                Some("early-session"),
                None,
                None,
                None,
                4 * DAY_NS + 1,
                usage_kind(Some(6), None, Some(6)),
            ),
            stored_row(
                "native-too-old",
                0,
                Some("early-session"),
                None,
                None,
                None,
                4 * DAY_NS - 1,
                usage_kind(Some(100), None, None),
            ),
            stored_row(
                "native-future",
                0,
                Some("early-session"),
                None,
                None,
                None,
                end,
                usage_kind(Some(100), None, None),
            ),
        ],
    );
    fixture.commit_source(
        HARNESS_B,
        vec![stored_row(
            "native-second-source",
            0,
            Some("common-session"),
            None,
            None,
            None,
            at,
            usage_kind(Some(1), None, None),
        )],
    );

    let query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: None,
        end_unix_ns: end,
    };
    let v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let v2 = query_usage_history(&fixture.compact, &query, None).unwrap();
    assert_eq!(v2, v1, "usage projection parity");

    let day6 = &v2.days[6];
    assert_eq!(day6.native.reports, 5);
    assert_eq!(day6.native.input_tokens.as_deref(), Some("18"));
    assert_eq!(day6.native.output_tokens.as_deref(), Some("7"));
    assert_eq!(day6.native.total_tokens.as_deref(), Some("12"));
    assert_eq!(day6.span.reports, 2);
    assert_eq!(day6.span.input_tokens.as_deref(), Some("0"));
    assert_eq!(day6.span.cache_read_tokens.as_deref(), Some("10"));
    assert_eq!(day6.traces.traces, 2);
    assert_eq!(day6.traces.reported_error_traces, 1);
    assert_eq!(day6.traces.partial_traces, 0);
    assert_eq!(day6.traces.tokens.reports, 2);
    assert_eq!(day6.traces.tokens.cache_read_tokens.as_deref(), Some("10"));
    assert_eq!(day6.traces.traces_missing_exact_cost, 0);
    let logs = day6.logs.as_ref().expect("log day");
    assert_eq!(logs.logs, 1);
    assert_eq!(logs.reported_errors, 1);
    assert_eq!(logs.tokens.input_tokens.as_deref(), Some("7"));
    assert_eq!(day6.combined.excluded_native_reports, 2);
    assert_eq!(day6.combined.excluded_telemetry_reports, 2);
    assert_eq!(day6.combined.tokens.reports, 4);
    assert_eq!(day6.combined.tokens.input_tokens.as_deref(), Some("8"));
    assert_eq!(day6.combined.tokens.output_tokens.as_deref(), Some("5"));
    assert_eq!(day6.combined.tokens.cache_read_tokens, None);
    assert_eq!(day6.combined.tokens.total_tokens.as_deref(), Some("0"));
    assert_eq!(day6.combined.costs.len(), 2);
    assert_eq!(day6.combined.costs[0].currency, "EUR");
    assert_eq!(day6.combined.costs[0].nanounits, "8");
    assert_eq!(day6.combined.costs[1].currency, "USD");
    assert_eq!(day6.combined.costs[1].nanounits, "500");
    assert_eq!(v2.days[0].native.input_tokens.as_deref(), Some("6"));
    assert_eq!(v2.days[5].native.input_tokens, None);

    let scoped_query = |session: &str| UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(HARNESS_A).unwrap()),
        session_id: Some(session.into()),
        snapshot_id: None,
        end_unix_ns: end,
    };
    let unknown = scoped_query("unknown-session");
    assert_eq!(
        query_usage_history(&fixture.compact, &unknown, None).unwrap(),
        fixture.v1.query_usage_history(&unknown, None).unwrap()
    );
    let unknown = query_usage_history(&fixture.compact, &unknown, None).unwrap();
    assert_eq!(unknown.days[6].native.input_tokens, None);
    assert_eq!(unknown.days[6].native.output_tokens.as_deref(), Some("5"));
    let zero = scoped_query("zero-session");
    let zero = query_usage_history(&fixture.compact, &zero, None).unwrap();
    assert_eq!(zero.days[6].native.input_tokens.as_deref(), Some("0"));
    assert_eq!(zero.days[6].native.total_tokens.as_deref(), Some("0"));

    let pinned_snapshot = v2.snapshot_id;
    let corrected = stored_row(
        "native-overlap",
        1,
        Some("common-session"),
        Some("matching-worker"),
        Some("matching-turn"),
        None,
        at,
        usage_kind(Some(11), Some(2), Some(13)),
    );
    fixture.commit_source(HARNESS_A, vec![corrected]);
    let pinned_query = UsageHistoryQuery {
        snapshot_id: Some(pinned_snapshot),
        ..query.clone()
    };
    assert_eq!(
        query_usage_history(&fixture.compact, &pinned_query, None).unwrap(),
        fixture.v1.query_usage_history(&pinned_query, None).unwrap()
    );
    assert_eq!(
        query_usage_history(&fixture.compact, &pinned_query, None).unwrap(),
        v2
    );
    let latest_v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let latest_v2 = query_usage_history(&fixture.compact, &query, None).unwrap();
    assert_eq!(latest_v2, latest_v1);
    assert_eq!(latest_v2.days[6].native.input_tokens.as_deref(), Some("19"));
    assert_eq!(latest_v2.days[6].native.reports, 5);
    assert_eq!(
        latest_v2.days[6].combined.tokens.input_tokens.as_deref(),
        Some("8")
    );

    let allowed: BTreeSet<ExtensionId> = [HARNESS_A, OTLP]
        .into_iter()
        .map(|id| ExtensionId::parse(id).unwrap())
        .collect();
    let scoped = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(HARNESS_A).unwrap()),
        session_id: Some("common-session".into()),
        snapshot_id: None,
        end_unix_ns: end,
    };
    assert_eq!(
        query_usage_history(&fixture.compact, &scoped, Some(&allowed)).unwrap(),
        fixture
            .v1
            .query_usage_history(&scoped, Some(&allowed))
            .unwrap()
    );
    // An attributed span usage row with no retained native anchor at the
    // queried source/session is never joined into usage totals.
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &"8".repeat(32),
            &"8".repeat(16),
            "unbound-session",
            None,
            None,
            Some(HARNESS_A),
            at,
            TraceStatus::Ok,
            [Some(8), None, None, None, None, None],
            None,
            None,
        ),
    );
    let unbound = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(HARNESS_A).unwrap()),
        session_id: Some("unbound-session".into()),
        snapshot_id: None,
        end_unix_ns: end,
    };
    let v1_unbound = fixture
        .v1
        .query_usage_history(&unbound, Some(&allowed))
        .unwrap();
    let v2_unbound = query_usage_history(&fixture.compact, &unbound, Some(&allowed)).unwrap();
    assert_eq!(v2_unbound, v1_unbound);
    assert_eq!(v2_unbound.days[6].native.reports, 0);
    assert_eq!(v2_unbound.days[6].span.reports, 0);
    assert_eq!(v2_unbound.days[6].traces.traces, 0);

    let denied: BTreeSet<ExtensionId> = [ExtensionId::parse(OTLP).unwrap()].into_iter().collect();
    assert!(matches!(
        query_usage_history(&fixture.compact, &scoped, Some(&denied)),
        Err(StoreError::Invalid("usage source is unavailable"))
    ));
    assert!(matches!(
        fixture.v1.query_usage_history(&scoped, Some(&denied)),
        Err(StoreError::Invalid("usage source is unavailable"))
    ));
    assert!(matches!(
        query_usage_history(
            &fixture.compact,
            &UsageHistoryQuery {
                source_id: None,
                session_id: Some("orphan".into()),
                snapshot_id: None,
                end_unix_ns: end,
            },
            None
        ),
        Err(StoreError::Invalid(
            "usage session requires an exact source"
        ))
    ));
}

#[test]
fn v2_c09_trace() {
    let mut fixture = PairFixture::open("trace");
    let trace = "1".repeat(32);
    let linked_span = "1".repeat(16);
    let unlinked_span = "2".repeat(16);
    fixture.commit_source(
        HARNESS_A,
        vec![
            stored_row(
                "anchor",
                0,
                Some("session-1"),
                Some("worker-1"),
                Some("turn-1"),
                None,
                500,
                StoredKind::Activity {
                    category: "work".into(),
                },
            ),
            stored_row(
                "anchor-other",
                0,
                Some("session-1"),
                Some("worker-1"),
                Some("turn-2"),
                None,
                501,
                StoredKind::Activity {
                    category: "work".into(),
                },
            ),
            stored_row(
                "mcp-call",
                2,
                Some("session-1"),
                Some("worker-1"),
                Some("turn-1"),
                Some("operation-1"),
                502,
                StoredKind::McpCall {
                    server: Some("server".into()),
                    tool: Some("read_file".into()),
                    method: McpMethod::ToolsCall,
                    duration_ns: Some(5),
                    result: "succeeded".into(),
                },
            ),
        ],
    );
    let mut otlp_rows = trace_fixture(
        OTLP,
        &trace,
        &linked_span,
        "session-1",
        Some("worker-1"),
        Some("turn-1"),
        Some(HARNESS_A),
        10,
        TraceStatus::Ok,
        [Some(3), None, None, None, None, None],
        Some(("USD", 500)),
        Some((false, false)),
    );
    otlp_rows.extend(trace_fixture(
        OTLP,
        &trace,
        &unlinked_span,
        "session-1",
        None,
        None,
        None,
        11,
        TraceStatus::Ok,
        [Some(4), None, None, None, None, None],
        None,
        None,
    ));
    fixture.commit_source(OTLP, otlp_rows);
    fixture.commit_source(
        OTLP,
        vec![stored_row(
            &format!("otlp-progress:{}", "a".repeat(32)),
            0,
            Some("session-1"),
            Some("worker-1"),
            Some("turn-1"),
            None,
            13,
            StoredKind::TraceProgress(TraceProgress {
                trace_id: trace.clone(),
                target_source_id: Some(HARNESS_A.into()),
                stage: "running".into(),
                percent_basis_points: Some(5000),
            }),
        )],
    );

    let wrong_trace = "3".repeat(32);
    let wrong_trace_span = "3".repeat(16);
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &wrong_trace,
            &wrong_trace_span,
            "session-1",
            Some("worker-1"),
            Some("turn-other"),
            Some(HARNESS_A),
            14,
            TraceStatus::Ok,
            [Some(5), None, None, None, None, None],
            None,
            None,
        ),
    );
    let wrong_turn_span = wrong_trace_span.clone();

    let linked_query = ObservationQuery {
        harness_id: Some(HARNESS_A.into()),
        session_id: Some("session-1".into()),
        snapshot_id: None,
        before: None,
        limit: 64,
    };
    let v1_linked = fixture.v1.query_linked_traces(&linked_query).unwrap();
    let v2_linked = query_linked_traces(&fixture.compact, &linked_query, None).unwrap();
    assert_eq!(v2_linked, v1_linked);
    assert_eq!(v2_linked.observations.len(), 2);
    assert!(
        v2_linked
            .observations
            .iter()
            .any(|obs| obs.event_id == format!("otlp:{trace}:{linked_span}"))
    );
    assert!(
        v2_linked
            .observations
            .iter()
            .any(|obs| obs.event_id == format!("otlp-progress:{}", "a".repeat(32)))
    );
    assert!(
        !v2_linked
            .observations
            .iter()
            .any(|obs| obs.event_id == format!("otlp:{trace}:{unlinked_span}"))
    );
    // wrong_turn_span lives on its own trace only to prove it is not attached
    // to the main trace's turn, while the same-session unlinked span is in the
    // main trace without a target link.
    assert!(
        !v2_linked
            .observations
            .iter()
            .any(|obs| obs.event_id == format!("otlp:{wrong_trace}:{wrong_turn_span}"))
    );
    // Same session text on a trace without target/anchor proof is not a link.
    let turn_query = TraceTurnQuery {
        harness_id: HARNESS_A.into(),
        session_id: "session-1".into(),
        trace_source_id: OTLP.into(),
        trace_id: trace.clone(),
        snapshot_id: None,
    };
    let v1_turn = fixture.v1.resolve_trace_turn(&turn_query).unwrap();
    let v2_turn = resolve_trace_turn(&fixture.compact, &turn_query).unwrap();
    assert_eq!(v2_turn, v1_turn);
    let resolved = v2_turn.expect("exact linked turn");
    assert_eq!(resolved.turn_id, "turn-1");
    assert_eq!(resolved.worker_id.as_deref(), Some("worker-1"));

    let orphan_trace = "2".repeat(32);
    let orphan_span = "4".repeat(16);
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &orphan_trace,
            &orphan_span,
            "session-1",
            None,
            None,
            None,
            20,
            TraceStatus::Ok,
            [Some(1), None, None, None, None, None],
            None,
            None,
        ),
    );
    let orphan_query = TraceTurnQuery {
        trace_id: orphan_trace.clone(),
        ..turn_query.clone()
    };
    assert_eq!(
        resolve_trace_turn(&fixture.compact, &orphan_query).unwrap(),
        None
    );
    assert_eq!(fixture.v1.resolve_trace_turn(&orphan_query).unwrap(), None);
    let wrong_turn_query = TraceTurnQuery {
        trace_id: wrong_trace.clone(),
        ..turn_query.clone()
    };
    assert_eq!(
        resolve_trace_turn(&fixture.compact, &wrong_turn_query).unwrap(),
        None
    );
    assert_eq!(
        fixture.v1.resolve_trace_turn(&wrong_turn_query).unwrap(),
        None
    );

    let standalone = StandaloneTraceQuery {
        source_id: ExtensionId::parse(OTLP).unwrap(),
        session_id: "session-1".into(),
        trace_id: trace.clone(),
        worker_id: Some("worker-1".into()),
        snapshot_id: None,
        before: None,
        limit: 64,
    };
    let v1_standalone = fixture
        .v1
        .query_standalone_trace(&standalone, None)
        .unwrap();
    let v2_standalone = query_standalone_trace(&fixture.compact, &standalone, None).unwrap();
    assert_eq!(v2_standalone, v1_standalone);
    assert_eq!(v2_standalone.observations.len(), 4);
    assert!(matches!(
        query_standalone_trace(
            &fixture.compact,
            &StandaloneTraceQuery {
                source_id: ExtensionId::parse(HARNESS_A).unwrap(),
                ..standalone.clone()
            },
            None
        ),
        Err(StoreError::Invalid(_))
    ));

    // MCP trace page revalidates the exact retained call and both source ACLs.
    let trace_mcp = "5".repeat(32);
    let span_mcp = "5".repeat(16);
    let mut mcp_span = trace_fixture(
        OTLP,
        &trace_mcp,
        &span_mcp,
        "session-1",
        Some("worker-1"),
        Some("turn-1"),
        Some(HARNESS_A),
        30,
        TraceStatus::Ok,
        [None; 6],
        None,
        None,
    );
    if let StoredKind::TraceSpan(span) = &mut mcp_span[0].kind {
        span.target_operation_id = Some("operation-1".into());
    }
    fixture.commit_source(OTLP, mcp_span);
    let mcp_query = McpTraceQuery {
        source_id: ExtensionId::parse(HARNESS_A).unwrap(),
        event_id: "mcp-call".into(),
        revision: 2,
        snapshot_id: fixture
            .v1
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id,
        limit: 64,
        before: None,
    };
    let allowed: BTreeSet<ExtensionId> = [HARNESS_A, OTLP]
        .into_iter()
        .map(|id| ExtensionId::parse(id).unwrap())
        .collect();
    let v1_mcp = fixture
        .v1
        .query_mcp_traces(&mcp_query, Some(&allowed))
        .unwrap();
    let v2_mcp = query_mcp_traces(&fixture.compact, &mcp_query, Some(&allowed)).unwrap();
    assert_eq!(v2_mcp, v1_mcp);
    assert_eq!(v2_mcp.as_ref().unwrap().observations.len(), 1);
    assert_eq!(
        query_mcp_traces(
            &fixture.compact,
            &mcp_query,
            Some(&BTreeSet::from([ExtensionId::parse(OTLP).unwrap()]))
        )
        .unwrap(),
        None
    );
}

#[test]
fn v2_c09_sparse() {
    let mut fixture = PairFixture::open("sparse");
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &"9".repeat(32),
            &"9".repeat(16),
            "session-sparse",
            None,
            None,
            None,
            300,
            TraceStatus::Ok,
            [Some(1), None, None, None, None, None],
            None,
            None,
        ),
    );
    fixture.commit_source(
        OTLP,
        vec![stored_row(
            &format!("otlp-log:{}", "c".repeat(64)),
            0,
            Some("session-sparse"),
            None,
            None,
            None,
            310,
            StoredKind::OtlpActivityLog(OtlpActivityLog {
                reported_error: false,
                target_source_id: None,
                usage: Some(LogTokenUsage {
                    input_tokens: Some(1),
                    output_tokens: None,
                    cache_read_input_tokens: None,
                    cache_write_input_tokens: None,
                    reasoning_output_tokens: None,
                    total_tokens: None,
                }),
                cost: None,
            }),
        )],
    );
    fixture.commit_source(
        HARNESS_A,
        vec![
            stored_row(
                "work",
                0,
                Some("session-sparse"),
                None,
                None,
                None,
                100,
                StoredKind::Tool {
                    category: "shell".into(),
                    result: "succeeded".into(),
                    operation: None,
                },
            ),
            stored_row(
                "usage",
                0,
                Some("session-sparse"),
                None,
                None,
                None,
                200,
                usage_kind(Some(1), None, None),
            ),
            stored_row(
                "credits",
                0,
                Some("session-sparse"),
                None,
                None,
                None,
                210,
                StoredKind::CreditUsage { nanocredits: 7 },
            ),
            stored_row(
                "relationship",
                0,
                Some("session-sparse"),
                None,
                None,
                None,
                220,
                StoredKind::Relationship {
                    relationship_kind: RelationshipKind::Delegated,
                    parent_session_id: "parent-session".into(),
                },
            ),
        ],
    );
    let scoped = ObservationQuery {
        harness_id: Some(HARNESS_A.into()),
        session_id: Some("session-sparse".into()),
        snapshot_id: None,
        before: None,
        limit: 1,
    };
    for query in [scoped.clone(), ObservationQuery::latest(1)] {
        let v1 = fixture
            .v1
            .query_projected_history(&query, &HistoryProjection::WorkLog, None, None, None)
            .unwrap();
        let v2 = query_projected_history(
            &fixture.compact,
            &query,
            &HistoryProjection::WorkLog,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(v2, v1);
        assert_eq!(v2.observations.len(), 1);
        assert_eq!(v2.observations[0].event_id, "work");
        assert!(!v2.has_more);
    }
    for projection in [
        HistoryProjection::Traces { trace_id: None },
        HistoryProjection::Progress { trace_id: None },
        HistoryProjection::Mcp { query: None },
    ] {
        let query = ObservationQuery {
            harness_id: Some(HARNESS_A.into()),
            session_id: Some("session-sparse".into()),
            snapshot_id: None,
            before: None,
            limit: 64,
        };
        let v1 = fixture
            .v1
            .query_projected_history(&query, &projection, None, None, None)
            .unwrap();
        let v2 = query_projected_history(&fixture.compact, &query, &projection, None, None, None)
            .unwrap();
        assert_eq!(v2, v1, "sparse projection parity for {projection:?}");
        assert!(v2.observations.is_empty());
    }
}

#[test]
fn v2_c09_access() {
    let mut fixture = PairFixture::open("access");
    let source = ExtensionId::parse(HARNESS_A).unwrap();
    let probe_scope =
        ContentGrantScope::new(source.clone(), ContentKind::CodexCommandDetail, [7; 32]);
    let v1_grant = fixture.v1.grant_content(&probe_scope).unwrap();
    let v2_grant = grant_content(&fixture.compact, &probe_scope).unwrap();
    assert_eq!(v1_grant.epoch(), v2_grant.epoch());
    verify_content_grant(&fixture.compact, &probe_scope, &v2_grant).unwrap();
    let cursor = format!(
        "v2:1:2:3:{}:{}:{}:opaque",
        "a".repeat(64),
        "b".repeat(64),
        "c".repeat(64)
    );
    let identity = ObservationIdentity {
        scope: StoredScope::Session,
        session_id: Some("session-one".into()),
        worker_id: None,
        turn_id: Some("turn-one".into()),
        operation_id: Some("command-one".into()),
    };
    let command = StoredObservation {
        event_id: "command-event".into(),
        revision: 0,
        identity,
        observed_at_unix_ns: 30,
        kind: StoredKind::Tool {
            category: "shell".into(),
            result: "succeeded".into(),
            operation: None,
        },
    };
    fixture.commit_source_with_cursor(HARNESS_A, cursor.clone(), vec![command]);
    let selection = CodexOperationSelection {
        session_id: "session-one",
        worker_id: None,
        event_id: "command-event",
        revision: 0,
        operation_id: "command-one",
        turn_id: Some("turn-one"),
    };
    let v1_evidence = fixture
        .v1
        .current_codex_operation_evidence(&probe_scope, &v1_grant, &selection)
        .unwrap();
    let v2_evidence =
        current_codex_operation_evidence(&fixture.compact, &probe_scope, &v2_grant, &selection)
            .unwrap();
    assert!(v1_evidence.is_some());
    assert_eq!(v2_evidence, v1_evidence);
    assert_eq!(v2_evidence.as_ref().unwrap().cursor, cursor);

    assert!(
        fixture
            .v1
            .revoke_content(&source, ContentKind::CodexCommandDetail)
            .unwrap()
    );
    assert!(revoke_content(&fixture.compact, &source, ContentKind::CodexCommandDetail).unwrap());
    assert!(!revoke_content(&fixture.compact, &source, ContentKind::CodexCommandDetail).unwrap());
    assert!(matches!(
        fixture
            .v1
            .current_codex_operation_evidence(&probe_scope, &v1_grant, &selection),
        Err(StoreError::StaleContentGrant)
    ));
    assert!(matches!(
        current_codex_operation_evidence(&fixture.compact, &probe_scope, &v2_grant, &selection),
        Err(StoreError::StaleContentGrant)
    ));
    let renewed_v1 = fixture.v1.grant_content(&probe_scope).unwrap();
    let renewed_v2 = grant_content(&fixture.compact, &probe_scope).unwrap();
    assert_eq!(renewed_v1.epoch(), renewed_v2.epoch());
    assert_eq!(renewed_v2.epoch(), v2_grant.epoch() + 1);
    assert!(matches!(
        current_codex_operation_evidence(&fixture.compact, &probe_scope, &v2_grant, &selection),
        Err(StoreError::StaleContentGrant)
    ));
    assert!(
        current_codex_operation_evidence(&fixture.compact, &probe_scope, &renewed_v2, &selection)
            .unwrap()
            .is_some()
    );

    let trace = "7".repeat(32);
    let span = "7".repeat(16);
    fixture.commit_source(
        OTLP,
        vec![stored_row(
            &format!("otlp:{trace}:{span}"),
            0,
            Some("session-eval"),
            None,
            None,
            None,
            40,
            StoredKind::TraceSpan(TraceSpan {
                trace_id: trace.clone(),
                span_id: span.clone(),
                parent_span_id: None,
                target_source_id: None,
                target_operation_id: None,
                started_at_unix_ns: 39,
                status: TraceStatus::Ok,
            }),
        )],
    );
    let outcome = EvalOutcome {
        trace_id: trace.clone(),
        passed: false,
        task_id: Some("task-access".into()),
        provider_model: None,
        scores: vec![crate::EvalScore {
            scorer: "tests".into(),
            passed: Some(false),
            score: None,
        }],
    };
    let detail = EvalDetailRecord {
        trace_id: trace.clone(),
        detail: EvalResultDetail {
            error: Some("assertion failed".into()),
            scores: vec![EvalScoreDetail {
                score_index: 0,
                detail: "expected true".into(),
            }],
        },
    };
    let otlp = ExtensionId::parse(OTLP).unwrap();
    let v1_report = fixture
        .v1
        .import_eval_outcomes_with_details(
            &otlp,
            std::slice::from_ref(&outcome),
            std::slice::from_ref(&detail),
        )
        .unwrap();
    let v2_report = import_eval_outcomes_with_details(
        &mut fixture.compact,
        &otlp,
        std::slice::from_ref(&outcome),
        std::slice::from_ref(&detail),
    )
    .unwrap();
    assert_eq!(v2_report, v1_report);
    let eval_scope = crate::eval_detail_grant_scope(&otlp).unwrap();
    let v1_eval_grant = fixture.v1.grant_content(&eval_scope).unwrap();
    let v2_eval_grant = grant_content(&fixture.compact, &eval_scope).unwrap();
    assert_eq!(v2_eval_grant.epoch(), v1_eval_grant.epoch());
    let evidence_snapshot = fixture
        .v1
        .query_observations(&ObservationQuery::latest(1))
        .unwrap()
        .snapshot_id;
    let selected_query = SelectedEvalQuery {
        trace_id: trace.clone(),
        evidence_snapshot,
        view: EvalQuery::Latest {
            after_trace_id: None,
            limit: 8,
        },
    };
    let v1_selected = fixture
        .v1
        .query_selected_eval_outcomes(&otlp, &selected_query)
        .unwrap()
        .unwrap();
    let v2_selected = query_selected_eval_outcomes(&fixture.compact, &otlp, &selected_query)
        .unwrap()
        .unwrap();
    assert_eq!(v2_selected.current_revision, v1_selected.current_revision);
    assert_eq!(
        v2_selected.page.next_trace_id,
        v1_selected.page.next_trace_id
    );
    assert_eq!(
        v2_selected.page.next_before_revision,
        v1_selected.page.next_before_revision
    );
    assert_eq!(
        v2_selected.page.outcomes.len(),
        v1_selected.page.outcomes.len()
    );
    assert_eq!(
        v2_selected.page.outcomes[0].outcome,
        v1_selected.page.outcomes[0].outcome
    );
    assert_eq!(
        v2_selected.page.outcomes[0].revision,
        v1_selected.page.outcomes[0].revision
    );
    let detail_selection = v2_selected.page.outcomes[0]
        .detail_selection
        .clone()
        .expect("detail selection");
    assert_eq!(detail_selection.receipt_id.len(), 32);
    let detail_text = with_eval_result_detail(&fixture.compact, &detail_selection, |detail| {
        detail.error.clone()
    })
    .unwrap()
    .unwrap();
    assert_eq!(detail_text.as_deref(), Some("assertion failed"));
    let history_identity: String = fixture
        .compact
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key='history_identity'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let finding = EvalFindingSelection {
        detail: detail_selection.clone(),
        history_identity,
        evidence_snapshot: detail_selection.snapshot_id,
    };
    let finding_text =
        with_failed_eval_finding(&fixture.compact, &finding, |detail| detail.error.clone())
            .unwrap()
            .unwrap();
    assert_eq!(finding_text.as_deref(), Some("assertion failed"));
    assert!(revoke_content(&fixture.compact, &otlp, ContentKind::EvalResultDetail).unwrap());
    assert!(matches!(
        with_eval_result_detail(&fixture.compact, &detail_selection, |_| ()),
        Err(StoreError::StaleContentGrant)
    ));
    let renewed_eval = grant_content(&fixture.compact, &eval_scope).unwrap();
    fixture
        .compact
        .execute(
            "UPDATE agenturm_eval_details SET detail_json=NULL WHERE trace_source_id=?1 AND trace_id=?2",
            params![OTLP, trace],
        )
        .unwrap();
    assert!(
        matches!(
            with_eval_result_detail(&fixture.compact, &detail_selection, |_| ()),
            Ok(None)
        ),
        "withheld detail must not yield payload"
    );
    let _ = renewed_eval;

    let denied: BTreeSet<ExtensionId> = [ExtensionId::parse(OTLP_DENIED).unwrap()]
        .into_iter()
        .collect();
    let page = query_projected_history(
        &fixture.compact,
        &ObservationQuery::latest(64),
        &HistoryProjection::WorkLog,
        None,
        None,
        Some(&denied),
    )
    .unwrap();
    assert!(page.observations.is_empty());
    assert!(
        fixture
            .compact
            .query_row(
                "SELECT count(*) FROM agenturm_observations WHERE source_key = (SELECT source_key FROM agenturm_v2_source_keys WHERE source_id = ?1)",
                params![OTLP.as_bytes()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
            > 0
    );
}

#[test]
fn v2_c09_correction() {
    let mut fixture = PairFixture::open("correction");
    let source = HARNESS_A;
    let at = 10 * DAY_NS + 4;
    let original = stored_row(
        "turn-outcome",
        0,
        Some("session-corr"),
        None,
        Some("turn-corr"),
        None,
        at,
        StoredKind::Lifecycle {
            state: "failed".into(),
            reason_code: Some("boom".into()),
        },
    );
    let usage_original = stored_row(
        "usage-corr",
        0,
        Some("session-corr"),
        None,
        None,
        None,
        at,
        usage_kind(Some(5), None, None),
    );
    fixture.commit_source(source, vec![original.clone(), usage_original]);

    let query = ObservationQuery {
        harness_id: Some(source.into()),
        session_id: Some("session-corr".into()),
        snapshot_id: None,
        before: None,
        limit: 64,
    };
    let snapshot_before = fixture.v1.query_observations(&query).unwrap().snapshot_id;
    let v1_before = fixture
        .v1
        .query_projected_history(&query, &HistoryProjection::WorkflowAlerts, None, None, None)
        .unwrap();
    let v2_before = query_projected_history(
        &fixture.compact,
        &query,
        &HistoryProjection::WorkflowAlerts,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(v2_before, v1_before);

    let corrected = stored_row(
        "turn-outcome",
        1,
        Some("session-corr"),
        None,
        Some("turn-corr"),
        None,
        at + 1,
        StoredKind::Lifecycle {
            state: "completed".into(),
            reason_code: None,
        },
    );
    let usage_corrected = stored_row(
        "usage-corr",
        1,
        Some("session-corr"),
        None,
        None,
        None,
        at + 1,
        usage_kind(Some(9), None, None),
    );
    fixture.commit_source(source, vec![corrected.clone(), usage_corrected]);

    let v1_after = fixture
        .v1
        .query_projected_history(&query, &HistoryProjection::WorkflowAlerts, None, None, None)
        .unwrap();
    let v2_after = query_projected_history(
        &fixture.compact,
        &query,
        &HistoryProjection::WorkflowAlerts,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(v2_after, v1_after);
    assert_eq!(v2_after.observations.len(), 2);
    let corrected_observation = v2_after
        .observations
        .iter()
        .find(|obs| obs.event_id == corrected.event_id)
        .expect("corrected lifecycle");
    assert_eq!(corrected_observation.revision, corrected.revision);
    assert!(matches!(
        corrected_observation.kind,
        ObservationKind::Lifecycle { ref state, .. } if state == "completed"
    ));
    assert!(
        !v2_after
            .observations
            .iter()
            .any(|obs| obs.event_id == original.event_id && obs.revision == 0)
    );
    let old_query = ObservationQuery {
        snapshot_id: Some(snapshot_before),
        ..query.clone()
    };
    assert_eq!(
        query_projected_history(
            &fixture.compact,
            &old_query,
            &HistoryProjection::WorkflowAlerts,
            None,
            None,
            None,
        )
        .unwrap(),
        fixture
            .v1
            .query_projected_history(
                &old_query,
                &HistoryProjection::WorkflowAlerts,
                None,
                None,
                None,
            )
            .unwrap()
    );
    let v2_old = query_projected_history(
        &fixture.compact,
        &old_query,
        &HistoryProjection::WorkflowAlerts,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(v2_old.observations.len(), 2);
    let old_lifecycle = v2_old
        .observations
        .iter()
        .find(|obs| obs.event_id == original.event_id)
        .expect("original lifecycle");
    assert_eq!(old_lifecycle.revision, original.revision);
    assert!(matches!(
        old_lifecycle.kind,
        ObservationKind::Lifecycle { ref state, .. } if state == "failed"
    ));
    assert!(
        !v2_old
            .observations
            .iter()
            .any(|obs| obs.event_id == corrected.event_id && obs.revision == 1)
    );

    let usage_query = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(source).unwrap()),
        session_id: Some("session-corr".into()),
        snapshot_id: None,
        end_unix_ns: 10 * DAY_NS + 100,
    };
    let v1_usage = fixture.v1.query_usage_history(&usage_query, None).unwrap();
    let v2_usage = query_usage_history(&fixture.compact, &usage_query, None).unwrap();
    assert_eq!(v2_usage, v1_usage);
    assert_eq!(v2_usage.days[6].native.reports, 1);
    assert_eq!(v2_usage.days[6].native.input_tokens.as_deref(), Some("9"));

    let retired = stored_row(
        "retired-event",
        0,
        Some("session-retired"),
        None,
        Some("turn-retired"),
        None,
        200,
        StoredKind::Lifecycle {
            state: "failed".into(),
            reason_code: None,
        },
    );
    fixture.commit_source(source, vec![retired]);
    let event_digest: Vec<u8> = fixture
        .compact
        .query_row(
            "SELECT o.event_digest FROM agenturm_observations o JOIN agenturm_v2_source_keys s ON s.source_key=o.source_key WHERE s.source_id=?1 AND o.event_id=?2 AND o.revision=0",
            params![source.as_bytes(), "retired-event"],
            |row| row.get(0),
        )
        .unwrap();
    fixture
        .compact
        .execute(
            "INSERT INTO agenturm_retired_observations(source_id,event_id,revision,event_digest) VALUES (?1,?2,1,?3)",
            params![source, "retired-event", event_digest],
        )
        .unwrap();
    let v2_retired = query_projected_history(
        &fixture.compact,
        &ObservationQuery {
            harness_id: Some(source.into()),
            session_id: Some("session-retired".into()),
            snapshot_id: None,
            before: None,
            limit: 64,
        },
        &HistoryProjection::WorkflowAlerts,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(v2_retired.observations.is_empty());
    assert!(!v2_retired.has_more);
}

// ---------------------------------------------------------------------------
// Shared parity and retention helpers
// ---------------------------------------------------------------------------

const MAX_WALK_PAGES: usize = 2_000;

fn walk_projected_pair(
    fixture: &PairFixture,
    base: &ObservationQuery,
    projection: &HistoryProjection,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    allowed: Option<&BTreeSet<ExtensionId>>,
    limit: usize,
) -> Vec<agenturm_kernel::Observation> {
    let mut query = base.clone();
    query.limit = limit;
    let mut all = Vec::new();
    for page_index in 0..MAX_WALK_PAGES {
        let v1 = fixture
            .v1
            .query_projected_history(&query, projection, turn_id, worker_filter, allowed)
            .unwrap_or_else(|error| panic!("v1 projection page {page_index}: {error}"));
        let v2 = query_projected_history(
            &fixture.compact,
            &query,
            projection,
            turn_id,
            worker_filter,
            allowed,
        )
        .unwrap_or_else(|error| panic!("v2 projection page {page_index}: {error}"));
        assert_eq!(
            v2, v1,
            "projection {projection:?} limit {limit} page {page_index}"
        );
        all.extend(v2.observations.iter().cloned());
        if !v2.has_more {
            return all;
        }
        let Some(cursor) = v2.older_position() else {
            panic!("projection reported has_more without a cursor");
        };
        query.before = Some(cursor);
        query.snapshot_id = Some(v2.snapshot_id);
    }
    panic!("projection walk exceeded page bound");
}

fn table_exists_in(connection: &Connection, name: &str) -> bool {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
            [name],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
}

fn receipt_head_compact(connection: &Connection) -> i64 {
    let history: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM agenturm_history_batches",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let eval = if table_exists_in(connection, "agenturm_eval_detail_admissions") {
        connection
            .query_row(
                "SELECT COALESCE(MAX(sequence),0) FROM agenturm_eval_detail_admissions",
                [],
                |row| row.get(0),
            )
            .unwrap()
    } else {
        0
    };
    history.max(eval)
}

fn compact_prune_before(
    connection: &Connection,
    cutoff: u64,
) -> std::result::Result<(), StoreError> {
    let cutoff_i = i64::try_from(cutoff)
        .map_err(|_| StoreError::Invalid("retention cutoff exceeds SQLite INTEGER"))?;
    let transaction = connection.unchecked_transaction()?;
    let (current_cutoff, offset): (i64, i64) = transaction.query_row(
        "SELECT cutoff_unix_ns, snapshot_offset FROM agenturm_retention_state WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if cutoff_i < current_cutoff {
        return Err(StoreError::Invalid("retention cutoff cannot decrease"));
    }
    if cutoff_i == current_cutoff {
        transaction.commit()?;
        return Ok(());
    }
    let rows: Vec<(Vec<u8>, String, i64, Vec<u8>)> = transaction
        .prepare(
            "SELECT s.source_id, o.event_id, o.revision, o.event_digest
             FROM agenturm_observations o
             JOIN agenturm_v2_source_keys s ON s.source_key = o.source_key
             WHERE o.observed_at_unix_ns < ?1",
        )?
        .query_map([cutoff_i], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (source_bytes, event_id, revision, digest) in rows {
        let source_id = String::from_utf8(source_bytes)
            .map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
        transaction.execute(
            "INSERT OR IGNORE INTO agenturm_retired_observations
                (source_id, event_id, revision, event_digest)
             VALUES (?1, ?2, ?3, ?4)",
            params![source_id, event_id, revision, digest],
        )?;
        transaction.execute(
            "DELETE FROM agenturm_observations
             WHERE source_key=(SELECT source_key FROM agenturm_v2_source_keys WHERE source_id=CAST(?1 AS BLOB))
               AND event_id=?2 AND revision=?3",
            params![source_id, event_id, revision],
        )?;
    }
    if table_exists_in(&transaction, "agenturm_eval_outcomes") {
        transaction.execute_batch(
            "UPDATE agenturm_eval_outcomes AS evaluation SET outcome_json=NULL
             WHERE outcome_json IS NOT NULL AND NOT EXISTS (
                SELECT 1 FROM agenturm_observations o
                JOIN agenturm_v2_source_keys s ON s.source_key=o.source_key
                WHERE s.source_id=CAST(evaluation.trace_source_id AS BLOB)
                  AND o.scope='session' AND o.kind_code=26
                  AND json_extract(o.kind_json,'$.kind')='trace_span'
                  AND json_extract(o.kind_json,'$.trace_id')=evaluation.trace_id);",
        )?;
    }
    if table_exists_in(&transaction, "agenturm_eval_details") {
        transaction.execute_batch(
            "UPDATE agenturm_eval_details AS d SET detail_json=NULL
             WHERE detail_json IS NOT NULL AND NOT EXISTS (
                SELECT 1 FROM agenturm_observations o
                JOIN agenturm_v2_source_keys s ON s.source_key=o.source_key
                WHERE s.source_id=CAST(d.trace_source_id AS BLOB)
                  AND o.event_id=d.support_event_id AND o.revision=d.support_revision);",
        )?;
    }
    let head = receipt_head_compact(&transaction);
    let new_offset = offset + 1;
    let barrier = head
        .checked_add(new_offset)
        .ok_or(StoreError::Invalid("history snapshot ID is exhausted"))?;
    transaction.execute(
        "UPDATE agenturm_retention_state
         SET cutoff_unix_ns=?1, snapshot_offset=?2, minimum_snapshot_id=?3
         WHERE singleton=1",
        params![cutoff_i, new_offset, barrier],
    )?;
    transaction.commit()?;
    Ok(())
}

fn metric_point(
    _source: &str,
    series_id: &str,
    name: &str,
    service: &str,
    at: u64,
    value: i64,
    exemplar_trace: Option<(&str, &str)>,
) -> StoredObservation {
    let body = MetricPoint {
        series: MetricSeries {
            id: series_id.into(),
            name: name.into(),
            unit: "{request}".into(),
            service: Some(service.into()),
            scope: None,
            kind: MetricKind::Gauge,
            temporality: MetricTemporality::Unspecified,
            monotonic: None,
        },
        start_unix_ns: None,
        flags: 0,
        data: MetricData::Gauge {
            value: Some(MetricNumber::Int(value)),
        },
        exemplars: exemplar_trace
            .map(|(trace, span)| {
                vec![MetricExemplar {
                    time_unix_ns: at,
                    value: Some(MetricNumber::Int(value)),
                    trace_id: Some(trace.into()),
                    span_id: Some(span.into()),
                }]
            })
            .unwrap_or_default(),
    };
    stored_row(
        &body.event_id(at),
        0,
        None,
        None,
        None,
        None,
        at,
        StoredKind::MetricPoint(body),
    )
}

fn compare_metric(
    fixture: &PairFixture,
    query: &MetricHistoryQuery,
    allowed: Option<&BTreeSet<ExtensionId>>,
) -> MetricHistoryPage {
    let v1 = fixture
        .v1
        .query_metric_history(query, allowed)
        .unwrap_or_else(|error| panic!("v1 metric: {error}"));
    let v2 = query_metric_history(&fixture.compact, query, allowed)
        .unwrap_or_else(|error| panic!("v2 metric: {error}"));
    assert_eq!(v2, v1);
    v2
}

fn metric_descriptor(anchor: &StoredObservation, description: &str) -> StoredObservation {
    let StoredKind::MetricPoint(point) = &anchor.kind else {
        panic!("metric point fixture");
    };
    let descriptor = MetricDescriptor {
        series_id: point.series.id.clone(),
        point_event_id: anchor.event_id.clone(),
        description: description.into(),
    };
    stored_row(
        &crate::metric_history::metric_descriptor_event_id(&descriptor),
        0,
        None,
        None,
        None,
        None,
        anchor.observed_at_unix_ns,
        StoredKind::MetricDescriptor(descriptor),
    )
}

#[test]
fn v2_c09_projection_parity() {
    let mut fixture = PairFixture::open("projection-parity");
    let trace = "a".repeat(32);
    let span = "b".repeat(16);
    let unlinked_trace = "e".repeat(32);
    let unlinked_span = "f".repeat(16);
    let mcp_trace = "c".repeat(32);
    let mcp_span = "d".repeat(16);

    fixture.commit_source(
        HARNESS_A,
        vec![
            stored_row(
                "act-1",
                0,
                Some("session-alpha"),
                None,
                None,
                None,
                100,
                StoredKind::Activity {
                    category: "work".into(),
                },
            ),
            stored_row(
                "act-turn",
                0,
                Some("session-alpha"),
                None,
                Some("turn-1"),
                None,
                105,
                StoredKind::Activity {
                    category: "work".into(),
                },
            ),
            stored_row(
                "life-1",
                0,
                Some("session-alpha"),
                None,
                Some("turn-1"),
                None,
                110,
                StoredKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            ),
            stored_row(
                "tool-1",
                0,
                Some("session-alpha"),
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
                "msg-1",
                0,
                Some("session-alpha"),
                None,
                Some("turn-1"),
                None,
                130,
                StoredKind::Message {
                    role: "user".into(),
                },
            ),
            stored_row(
                "msg-a",
                0,
                Some("session-alpha"),
                None,
                Some("turn-1"),
                None,
                135,
                StoredKind::Message {
                    role: "assistant".into(),
                },
            ),
            stored_row(
                "req-approval",
                0,
                Some("session-alpha"),
                None,
                Some("turn-1"),
                None,
                140,
                StoredKind::NativeRequest(NativeRequest {
                    request_id: "1".repeat(64),
                    request_kind: NativeRequestKind::Approval,
                    state: NativeRequestState::Requested,
                }),
            ),
            stored_row(
                "perm-1",
                0,
                Some("session-alpha"),
                None,
                Some("turn-1"),
                None,
                145,
                StoredKind::PermissionDecision(PermissionDecision {
                    request_id: Some("1".repeat(64)),
                    decision: PermissionDecisionKind::Allowed,
                    capability: "shell".into(),
                    target: "command".into(),
                    scope: PermissionScope::Session,
                    origin: PermissionOrigin::User,
                }),
            ),
            stored_row(
                "req-input",
                0,
                Some("session-alpha"),
                None,
                Some("turn-2"),
                None,
                150,
                StoredKind::NativeRequest(NativeRequest {
                    request_id: "2".repeat(64),
                    request_kind: NativeRequestKind::UserInput,
                    state: NativeRequestState::Requested,
                }),
            ),
            stored_row(
                "edit-1",
                0,
                Some("session-beta"),
                Some("worker-a"),
                Some("turn-2"),
                Some("op-edit"),
                160,
                StoredKind::FileEdit(FileEdit {
                    added: 1,
                    updated: 0,
                    deleted: 0,
                    moved: 0,
                }),
            ),
            stored_row(
                "spawn-1",
                0,
                Some("session-beta"),
                Some("parent-worker"),
                Some("turn-2"),
                Some("op-spawn"),
                165,
                StoredKind::WorkerSpawn(WorkerSpawn {
                    child_worker_id: "child-worker".into(),
                }),
            ),
            stored_row(
                "launch-1",
                0,
                Some("session-beta"),
                Some("parent-worker"),
                Some("turn-2"),
                Some("op-launch"),
                166,
                StoredKind::WorkerLaunch(WorkerLaunch {
                    child_worker_id: "launch-worker".into(),
                }),
            ),
            stored_row(
                "usage-native",
                0,
                Some("session-alpha"),
                None,
                None,
                None,
                170,
                usage_kind(Some(5), Some(2), Some(7)),
            ),
            stored_row(
                "cost-native",
                0,
                Some("session-alpha"),
                None,
                None,
                None,
                175,
                StoredKind::ReportedCost(ReportedCost {
                    currency: "USD".into(),
                    nanounits: 100,
                    span: None,
                    native_origin: None,
                }),
            ),
            stored_row(
                "mcp-call",
                0,
                Some("session-alpha"),
                None,
                Some("turn-1"),
                Some("op-mcp"),
                180,
                StoredKind::McpCall {
                    server: Some("server".into()),
                    tool: Some("read_file".into()),
                    method: McpMethod::ToolsCall,
                    duration_ns: Some(5),
                    result: "succeeded".into(),
                },
            ),
            stored_row(
                "check-1",
                0,
                Some("session-alpha"),
                None,
                Some("turn-1"),
                None,
                190,
                StoredKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            ),
            stored_row(
                "rel-1",
                0,
                Some("session-alpha"),
                None,
                None,
                None,
                200,
                StoredKind::Relationship {
                    relationship_kind: RelationshipKind::Delegated,
                    parent_session_id: "parent-session".into(),
                },
            ),
            stored_row(
                "act-worker",
                0,
                Some("session-beta"),
                Some("worker-a"),
                Some("turn-2"),
                None,
                205,
                StoredKind::Activity {
                    category: "worker-work".into(),
                },
            ),
            stored_row(
                "life-2",
                0,
                Some("session-beta"),
                Some("worker-a"),
                Some("turn-2"),
                None,
                210,
                StoredKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
            stored_row(
                "started-1",
                0,
                Some("session-gamma"),
                None,
                None,
                None,
                220,
                StoredKind::SessionStarted,
            ),
        ],
    );
    fixture.commit_source(
        HARNESS_B,
        vec![stored_row(
            "usage-b",
            0,
            Some("session-alpha"),
            None,
            None,
            None,
            305,
            usage_kind(Some(1), None, None),
        )],
    );
    let mut trace_rows = trace_fixture(
        OTLP,
        &trace,
        &span,
        "session-alpha",
        None,
        Some("turn-1"),
        Some(HARNESS_A),
        10,
        TraceStatus::Ok,
        [Some(3), None, Some(5), None, None, None],
        Some(("USD", 500)),
        Some((false, false)),
    );
    trace_rows.extend(trace_fixture(
        OTLP,
        &unlinked_trace,
        &unlinked_span,
        "session-alpha",
        None,
        None,
        None,
        11,
        TraceStatus::Ok,
        [Some(1), None, None, None, None, None],
        None,
        None,
    ));
    fixture.commit_source(OTLP, trace_rows);
    fixture.commit_source(
        OTLP,
        vec![stored_row(
            &format!("otlp-progress:{trace}"),
            0,
            Some("session-alpha"),
            None,
            Some("turn-1"),
            None,
            13,
            StoredKind::TraceProgress(TraceProgress {
                trace_id: trace.clone(),
                target_source_id: Some(HARNESS_A.into()),
                stage: "running".into(),
                percent_basis_points: Some(5000),
            }),
        )],
    );
    let mut mcp_span_row = trace_fixture(
        OTLP,
        &mcp_trace,
        &mcp_span,
        "session-alpha",
        None,
        Some("turn-1"),
        Some(HARNESS_A),
        14,
        TraceStatus::Ok,
        [None; 6],
        None,
        None,
    );
    if let StoredKind::TraceSpan(body) = &mut mcp_span_row[0].kind {
        body.target_operation_id = Some("op-mcp".into());
    }
    fixture.commit_source(OTLP, mcp_span_row);
    fixture.commit_source(
        OTLP_DENIED,
        vec![stored_row(
            "usage-denied",
            0,
            Some("session-alpha"),
            None,
            None,
            None,
            175,
            usage_kind(Some(100), None, None),
        )],
    );

    let projections = vec![
        HistoryProjection::Activity,
        HistoryProjection::Traces { trace_id: None },
        HistoryProjection::Progress { trace_id: None },
        HistoryProjection::Mcp { query: None },
        HistoryProjection::Usage,
        HistoryProjection::Relationships,
        HistoryProjection::WorkflowAlerts,
        HistoryProjection::RequestTransitions,
        HistoryProjection::Permissions,
        HistoryProjection::WorkLog,
    ];
    let global = ObservationQuery::latest(1);
    for projection in &projections {
        for limit in [1, 7] {
            let rows = walk_projected_pair(&fixture, &global, projection, None, None, None, limit);
            assert!(
                !rows.is_empty(),
                "projection {projection:?} should have rows"
            );
        }
    }
    let scoped = ObservationQuery {
        harness_id: Some(HARNESS_A.into()),
        session_id: Some("session-alpha".into()),
        snapshot_id: None,
        before: None,
        limit: 1,
    };
    for projection in &projections {
        let _ = walk_projected_pair(&fixture, &scoped, projection, None, None, None, 2);
    }

    // Empty scope pages match exactly for every projection.
    let missing_scope = ObservationQuery {
        harness_id: Some(HARNESS_A.into()),
        session_id: Some("missing-session".into()),
        snapshot_id: None,
        before: None,
        limit: 7,
    };
    for projection in &projections {
        let v1 = fixture
            .v1
            .query_projected_history(&missing_scope, projection, None, None, None)
            .unwrap();
        let v2 = query_projected_history(
            &fixture.compact,
            &missing_scope,
            projection,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(v2, v1);
        assert!(v2.observations.is_empty());
        assert!(!v2.has_more);
    }
    // Exact trace and progress projections.
    let otlp_scope = ObservationQuery {
        harness_id: Some(OTLP.into()),
        session_id: Some("session-alpha".into()),
        snapshot_id: None,
        before: None,
        limit: 7,
    };
    let trace_rows = walk_projected_pair(
        &fixture,
        &otlp_scope,
        &HistoryProjection::Traces {
            trace_id: Some(trace.clone()),
        },
        None,
        None,
        None,
        1,
    );
    assert!(trace_rows.iter().any(|row| {
        matches!(&row.kind, ObservationKind::TraceSpan(body) if body.trace_id == trace)
    }));
    assert!(trace_rows.iter().any(|row| {
        matches!(&row.kind, ObservationKind::SpanTokenUsage(usage) if usage.span.trace_id == trace)
    }));
    assert!(trace_rows.iter().any(|row| {
        matches!(&row.kind, ObservationKind::TraceProgress(progress) if progress.trace_id == trace)
    }));
    assert!(!trace_rows.iter().any(|row| {
        matches!(
            &row.kind,
            ObservationKind::ReportedCost(_) | ObservationKind::TraceSpanSummary(_)
        )
    }));
    let progress_rows = walk_projected_pair(
        &fixture,
        &otlp_scope,
        &HistoryProjection::Progress {
            trace_id: Some(trace.clone()),
        },
        None,
        None,
        None,
        1,
    );
    assert_eq!(progress_rows.len(), 1);
    assert!(matches!(
        progress_rows[0].kind,
        ObservationKind::TraceProgress(_)
    ));

    // MCP literal search and invalid search parity.
    for term in ["read", "READ_FILE", "tools/call", "succeeded", "%"] {
        let rows = walk_projected_pair(
            &fixture,
            &global,
            &HistoryProjection::Mcp {
                query: Some(term.into()),
            },
            None,
            None,
            None,
            1,
        );
        if term == "%" {
            assert!(rows.is_empty());
        }
    }
    for query_text in [" ", "bad\nquery"] {
        let bad = HistoryProjection::Mcp {
            query: Some(query_text.into()),
        };
        assert!(matches!(
            fixture
                .v1
                .query_projected_history(&global, &bad, None, None, None),
            Err(StoreError::Invalid("invalid MCP history search term"))
        ));
        assert!(matches!(
            query_projected_history(&fixture.compact, &global, &bad, None, None, None),
            Err(StoreError::Invalid("invalid MCP history search term"))
        ));
    }
    let bad_trace = HistoryProjection::Traces {
        trace_id: Some("not-a-trace".into()),
    };
    assert!(matches!(
        query_projected_history(&fixture.compact, &global, &bad_trace, None, None, None),
        Err(StoreError::Invalid(
            "exact trace history requires a telemetry source and trace"
        ))
    ));
    assert!(matches!(
        fixture
            .v1
            .query_projected_history(&global, &bad_trace, None, None, None),
        Err(StoreError::Invalid(
            "exact trace history requires a telemetry source and trace"
        ))
    ));

    // Permission/work-log/request/relationship content controls.
    let permissions = walk_projected_pair(
        &fixture,
        &global,
        &HistoryProjection::Permissions,
        None,
        None,
        None,
        7,
    );
    assert!(permissions.iter().any(|row| row.event_id == "perm-1"));
    assert!(permissions.iter().any(|row| row.event_id == "req-approval"));
    assert!(!permissions.iter().any(|row| row.event_id == "req-input"));
    let transitions = walk_projected_pair(
        &fixture,
        &global,
        &HistoryProjection::RequestTransitions,
        None,
        None,
        None,
        7,
    );
    assert!(transitions.iter().any(|row| row.event_id == "req-input"));
    let relationships = walk_projected_pair(
        &fixture,
        &global,
        &HistoryProjection::Relationships,
        None,
        None,
        None,
        7,
    );
    assert_eq!(relationships.len(), 3);
    let work_log = walk_projected_pair(
        &fixture,
        &global,
        &HistoryProjection::WorkLog,
        None,
        None,
        None,
        7,
    );
    assert!(work_log.iter().all(|row| !matches!(
        row.kind,
        ObservationKind::Usage { .. }
            | ObservationKind::CreditUsage { .. }
            | ObservationKind::ReportedCost(_)
            | ObservationKind::SpanTokenUsage(_)
            | ObservationKind::TraceSpan(_)
            | ObservationKind::TraceProgress(_)
            | ObservationKind::Relationship { .. }
    )));
    assert!(work_log.iter().any(|row| row.event_id == "mcp-call"));
    let scoped_work = ObservationQuery {
        harness_id: Some(HARNESS_A.into()),
        session_id: Some("session-beta".into()),
        snapshot_id: None,
        before: None,
        limit: 7,
    };
    let worker_rows = walk_projected_pair(
        &fixture,
        &scoped_work,
        &HistoryProjection::WorkLog,
        Some("turn-2"),
        Some(Some("worker-a")),
        None,
        2,
    );
    assert!(!worker_rows.is_empty());
    assert!(
        worker_rows
            .iter()
            .all(|row| row.identity.worker_id.as_deref() == Some("worker-a"))
    );
    let workerless = walk_projected_pair(
        &fixture,
        &scoped,
        &HistoryProjection::WorkLog,
        Some("turn-1"),
        Some(None),
        None,
        2,
    );
    assert!(!workerless.is_empty());
    assert!(
        workerless
            .iter()
            .all(|row| row.identity.worker_id.is_none())
    );
    assert!(matches!(
        query_projected_history(
            &fixture.compact,
            &global,
            &HistoryProjection::WorkLog,
            None,
            Some(None),
            None
        ),
        Err(StoreError::Invalid("worker history requires a native turn"))
    ));

    // Allowlist applies before paging and hides denied sources.
    let allowed: BTreeSet<ExtensionId> = [HARNESS_A, OTLP]
        .into_iter()
        .map(|id| ExtensionId::parse(id).unwrap())
        .collect();
    let allowed_rows = walk_projected_pair(
        &fixture,
        &ObservationQuery::latest(64),
        &HistoryProjection::Activity,
        None,
        None,
        Some(&allowed),
        3,
    );
    assert!(
        allowed_rows
            .iter()
            .all(|row| allowed.contains(&row.harness_id))
    );
    assert!(
        !allowed_rows
            .iter()
            .any(|row| row.event_id == "usage-denied")
    );
    assert!(!allowed_rows.iter().any(|row| row.event_id == "usage-b"));
    let denied: BTreeSet<ExtensionId> = [ExtensionId::parse(OTLP_DENIED).unwrap()]
        .into_iter()
        .collect();
    let denied_rows = walk_projected_pair(
        &fixture,
        &ObservationQuery::latest(64),
        &HistoryProjection::Activity,
        None,
        None,
        Some(&denied),
        3,
    );
    assert_eq!(denied_rows.len(), 1);
    assert_eq!(denied_rows[0].event_id, "usage-denied");

    // Cursor into excluded telemetry is refused by both implementations.
    let watermark = fixture
        .v1
        .query_observations(&ObservationQuery::latest(1))
        .unwrap()
        .snapshot_id;
    let usage_row = fixture
        .v1
        .query_observations(&ObservationQuery {
            harness_id: Some(HARNESS_A.into()),
            session_id: Some("session-alpha".into()),
            snapshot_id: Some(watermark),
            before: None,
            limit: 64,
        })
        .unwrap()
        .observations
        .into_iter()
        .find(|row| row.event_id == "usage-native")
        .unwrap();
    let forged_cursor = agenturm_kernel::ObservationPosition {
        observed_at_unix_ns: usage_row.observed_at_unix_ns,
        harness_id: usage_row.harness_id.as_str().into(),
        event_id: usage_row.event_id.clone(),
        revision: usage_row.revision,
        snapshot_id: watermark,
    };
    let forged = ObservationQuery {
        harness_id: Some(HARNESS_A.into()),
        session_id: Some("session-alpha".into()),
        snapshot_id: Some(watermark),
        before: Some(forged_cursor.clone()),
        limit: 1,
    };
    assert!(matches!(
        query_projected_history(
            &fixture.compact,
            &forged,
            &HistoryProjection::WorkLog,
            None,
            None,
            None
        ),
        Err(StoreError::Invalid(
            "history cursor does not match the projected scope"
        ))
    ));
    assert!(matches!(
        fixture
            .v1
            .query_projected_history(&forged, &HistoryProjection::WorkLog, None, None, None),
        Err(StoreError::Invalid(
            "history cursor does not match the projected scope"
        ))
    ));
    let mismatched_projection = query_projected_history(
        &fixture.compact,
        &ObservationQuery {
            harness_id: Some(HARNESS_A.into()),
            session_id: Some("session-alpha".into()),
            snapshot_id: Some(watermark),
            before: Some(forged_cursor),
            limit: 1,
        },
        &HistoryProjection::Traces { trace_id: None },
        None,
        None,
        None,
    );
    assert!(mismatched_projection.is_err());

    // Bounded compact read counters for a sparse work-log page.
    let (_, work) = query_projected_history_with_work(
        &fixture.compact,
        &ObservationQuery::latest(2),
        &HistoryProjection::WorkLog,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(work.returned_rows <= 2);
    assert_eq!(work.decoded_rows, work.returned_rows);
    assert!(work.selection_rows_fetched <= work.returned_rows + 8);
    assert!(work.source_metadata_rows <= 4096);
}

#[test]
fn v2_c09_metric_parity() {
    let mut fixture = PairFixture::open("metric-parity");
    let source = ExtensionId::parse(OTLP_METRIC).unwrap();
    let first = "0".repeat(64);
    let second = "1".repeat(64);
    let trace = "1".repeat(32);
    let span = "2".repeat(16);
    let point_one = metric_point(
        OTLP_METRIC,
        &first,
        "agent.requests",
        "agenturm-test",
        1,
        42,
        None,
    );
    let point_two = metric_point(
        OTLP_METRIC,
        &second,
        "queue.latency",
        "agenturm-test",
        2,
        7,
        Some((&trace, &span)),
    );
    let point_three = metric_point(
        OTLP_METRIC,
        &first,
        "agent.requests",
        "agenturm-test",
        3,
        43,
        None,
    );
    let desc_two = metric_descriptor(&point_two, "Queue latency 95%");
    fixture.commit_source(
        OTLP_METRIC,
        vec![point_one, desc_two, point_two.clone(), point_three.clone()],
    );
    fixture.commit_source(
        OTLP_METRIC,
        vec![stored_row(
            &format!("otlp:{trace}:{span}"),
            0,
            Some("metric-session"),
            None,
            None,
            None,
            4,
            StoredKind::TraceSpan(TraceSpan {
                trace_id: trace.clone(),
                span_id: span.clone(),
                parent_span_id: None,
                target_source_id: None,
                target_operation_id: None,
                started_at_unix_ns: 1,
                status: TraceStatus::Ok,
            }),
        )],
    );

    let series_query =
        |source_id, snapshot_id, after, search: Option<&str>, limit| MetricHistoryQuery::Series {
            source_id,
            snapshot_id,
            after,
            search: search.map(str::to_owned),
            limit,
        };
    let _ = fixture;
    // Empty catalog on an unknown but valid metric source.
    let empty_source = ExtensionId::parse("otlp.c09-empty").unwrap();
    let empty = compare_metric(
        &fixture,
        &series_query(Some(empty_source.clone()), None, None, None, 8),
        None,
    );
    let MetricHistoryPage::Series { rows, next, .. } = empty else {
        panic!("series");
    };
    assert!(rows.is_empty());
    assert!(next.is_none());

    let mut after = None;
    let mut series_snapshot = None;
    let mut series_pages = Vec::new();
    for _ in 0..20 {
        let page = compare_metric(
            &fixture,
            &series_query(None, series_snapshot, after.clone(), None, 1),
            None,
        );
        let MetricHistoryPage::Series {
            snapshot_id,
            rows,
            next,
        } = page
        else {
            panic!("series page");
        };
        series_pages.extend(rows);
        if let Some(next) = next {
            let wrong = series_query(
                None,
                Some(agenturm_kernel::ReadSnapshot::new(
                    snapshot_id.watermark() + 1,
                    snapshot_id.incarnation(),
                )),
                Some(next.clone()),
                None,
                1,
            );
            assert!(fixture.v1.query_metric_history(&wrong, None).is_err());
            assert!(query_metric_history(&fixture.compact, &wrong, None).is_err());
            series_snapshot = Some(snapshot_id);
            after = Some(next);
        } else {
            break;
        }
    }
    assert_eq!(series_pages.len(), 2);
    assert_eq!(series_pages[0].key.series_id, first);
    assert_eq!(series_pages[0].latest_unix_ns, 3);
    assert_eq!(
        series_pages[0]
            .latest_value
            .as_ref()
            .and_then(|latest| latest.number),
        Some(agenturm_kernel::metric::MetricNumber::Int(43))
    );
    assert_eq!(series_pages[1].key.series_id, second);
    assert_eq!(series_pages[1].latest_unix_ns, 2);
    assert!(series_pages[1].latest_value.is_some());
    assert_eq!(
        series_pages[1].description.as_deref(),
        Some("Queue latency 95%")
    );
    let filtered = compare_metric(
        &fixture,
        &series_query(Some(source.clone()), None, None, Some("LaTeNcY"), 8),
        None,
    );
    let MetricHistoryPage::Series {
        snapshot_id, next, ..
    } = filtered
    else {
        panic!("filtered series");
    };
    assert!(next.is_none());
    let literal = compare_metric(
        &fixture,
        &series_query(
            Some(source.clone()),
            Some(snapshot_id),
            None,
            Some("95%"),
            8,
        ),
        None,
    );
    let MetricHistoryPage::Series { rows, .. } = literal else {
        panic!("literal series");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key.series_id, second);
    let allowed = BTreeSet::from([source.clone(), empty_source]);
    let _ = compare_metric(
        &fixture,
        &series_query(None, None, None, None, 8),
        Some(&allowed),
    );
    let denied = BTreeSet::from([ExtensionId::parse(OTLP_DENIED).unwrap()]);
    for query in [
        series_query(Some(source.clone()), None, None, None, 8),
        series_query(None, None, None, None, 8),
    ] {
        if query.source_id().is_some() {
            assert!(matches!(
                query_metric_history(&fixture.compact, &query, Some(&denied)),
                Err(StoreError::Invalid("metric source is unavailable"))
            ));
            assert!(matches!(
                fixture.v1.query_metric_history(&query, Some(&denied)),
                Err(StoreError::Invalid("metric source is unavailable"))
            ));
        }
    }
    // Scoped global allowlist excludes other metric sources only when present.
    let _ = compare_metric(
        &fixture,
        &series_query(None, None, None, None, 8),
        Some(&denied),
    );

    // Points pages and snapshot pinning.
    let series = MetricSeriesKey {
        source_id: source.clone(),
        series_id: first.clone(),
    };
    let points_query =
        |series: MetricSeriesKey, snapshot_id, before, limit| MetricHistoryQuery::Points {
            series,
            snapshot_id,
            before,
            limit,
        };
    let first_points = compare_metric(
        &fixture,
        &points_query(series.clone(), snapshot_id, None, 1),
        None,
    );
    let MetricHistoryPage::Points {
        snapshot_id: point_snapshot,
        rows: point_rows,
        next: point_next,
    } = first_points
    else {
        panic!("points");
    };
    assert_eq!(point_rows.len(), 1);
    assert_eq!(point_rows[0].position.observed_at_unix_ns, 3);
    let next_position = point_next.expect("second point");
    let second_points = compare_metric(
        &fixture,
        &points_query(series.clone(), point_snapshot, Some(next_position), 8),
        None,
    );
    let MetricHistoryPage::Points { rows, .. } = &second_points else {
        panic!("points second");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].position.observed_at_unix_ns, 1);
    // Pin the older point and append a later point; the old snapshot remains stable.
    fixture.commit_source(
        OTLP_METRIC,
        vec![metric_point(
            OTLP_METRIC,
            &first,
            "agent.requests",
            "agenturm-test",
            5,
            99,
            None,
        )],
    );
    let pinned = points_query(series.clone(), point_snapshot, None, 8);
    assert_eq!(
        query_metric_history(&fixture.compact, &pinned, None).unwrap(),
        fixture.v1.query_metric_history(&pinned, None).unwrap()
    );

    // Exemplar trace resolution and negative controls.
    let point_two_position = MetricPointPosition {
        series: MetricSeriesKey {
            source_id: source.clone(),
            series_id: second.clone(),
        },
        snapshot_id: point_snapshot,
        observed_at_unix_ns: 2,
        event_id: point_two.event_id.clone(),
    };
    let exemplar_query = |point, exemplar_index| MetricHistoryQuery::Exemplar {
        point,
        exemplar_index,
    };
    let exemplar = compare_metric(
        &fixture,
        &exemplar_query(point_two_position.clone(), 0),
        None,
    );
    let MetricHistoryPage::Exemplar { trace: found } = exemplar else {
        panic!("exemplar");
    };
    let found = found.expect("exact retained trace");
    assert_eq!(found.source_id, source);
    assert_eq!(found.session_id, "metric-session");
    assert_eq!(found.span.span_id, span);
    assert_eq!(found.turn_id, None);
    let no_exemplar = MetricPointPosition {
        series: MetricSeriesKey {
            source_id: source.clone(),
            series_id: first.clone(),
        },
        snapshot_id: point_snapshot,
        observed_at_unix_ns: 3,
        event_id: point_three.event_id.clone(),
    };
    let MetricHistoryPage::Exemplar { trace: none } =
        compare_metric(&fixture, &exemplar_query(no_exemplar, 0), None)
    else {
        panic!("no exemplar");
    };
    assert!(none.is_none());
    assert!(matches!(
        query_metric_history(
            &fixture.compact,
            &exemplar_query(point_two_position.clone(), 16),
            None
        ),
        Err(StoreError::Invalid("metric exemplar index is invalid"))
    ));
    assert!(matches!(
        fixture
            .v1
            .query_metric_history(&exemplar_query(point_two_position.clone(), 16), None),
        Err(StoreError::Invalid("metric exemplar index is invalid"))
    ));
    // Cursor scope mismatch parity.
    let wrong_series = MetricSeriesKey {
        source_id: ExtensionId::parse(OTLP_METRIC).unwrap(),
        series_id: second.clone(),
    };
    let wrong_cursor = points_query(
        wrong_series,
        point_snapshot,
        Some(rows[0].position.clone()),
        1,
    );
    assert!(query_metric_history(&fixture.compact, &wrong_cursor, None).is_err());
    assert!(
        fixture
            .v1
            .query_metric_history(&wrong_cursor, None)
            .is_err()
    );
    let missing_series = MetricSeriesKey {
        source_id: source.clone(),
        series_id: "9".repeat(64),
    };
    let empty_points = compare_metric(
        &fixture,
        &points_query(missing_series, point_snapshot, None, 8),
        None,
    );
    let MetricHistoryPage::Points { rows, .. } = empty_points else {
        panic!("empty points");
    };
    assert!(rows.is_empty());
}

#[test]
fn v2_c09_metric_catalog_page_work_is_index_bounded() {
    let mut fixture = PairFixture::open("metric-catalog-work");
    let source = ExtensionId::parse(OTLP_METRIC).unwrap();
    let total = 4_096usize;
    for (batch_index, start) in (0..total).step_by(512).enumerate() {
        let observations = (start..(start + 512).min(total))
            .map(|index| {
                metric_point(
                    OTLP_METRIC,
                    &format!("{index:064x}"),
                    "catalog-work",
                    "agenturm-test",
                    index as u64 + 1,
                    index as i64,
                    None,
                )
            })
            .collect::<Vec<_>>();
        fixture.next_request += 1;
        let sequence = fixture.next_request;
        let next_cursor = format!("metric-work-cursor-{batch_index}");
        let batch = ObservationBatch {
            request_id: format!("c09-request-{sequence}"),
            source_id: OTLP_METRIC.to_owned(),
            expected_cursor: fixture.cursors.get(OTLP_METRIC).cloned(),
            next_cursor: next_cursor.clone(),
            observations,
        };
        let outcome = v2_admission::admit_compact_batch(&mut fixture.compact, &batch).unwrap();
        assert!(matches!(
            outcome,
            AdmissionOutcome::Committed { inserted: 512, .. }
        ));
        fixture.cursors.insert(OTLP_METRIC.to_owned(), next_cursor);
    }

    let query = MetricHistoryQuery::Series {
        source_id: Some(source),
        snapshot_id: None,
        after: None,
        search: None,
        limit: 1,
    };
    let mut work = super::v2_projection_metric::MetricCatalogWork::default();
    let page = super::v2_projection_metric::query_metric_history_with_work(
        &fixture.compact,
        &query,
        None,
        &mut work,
    )
    .unwrap();
    let MetricHistoryPage::Series { rows, next, .. } = page else {
        panic!("series page");
    };
    assert_eq!(rows.len(), 1);
    assert!(next.is_some());
    assert_eq!(work.source_rows, 1);
    assert_eq!(work.point_rows, 2);
    assert_eq!(work.description_lookups, 2);
    assert!(
        work.sqlite_vm_steps < 50_000,
        "metric catalog page used {} SQLite VM steps",
        work.sqlite_vm_steps
    );

    let mut plan = fixture
        .compact
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT json_extract(kind_json, '$.series.id')
             FROM agenturm_observations INDEXED BY agenturm_metric_series_points
             WHERE source_key = ?1 AND kind_code = 13
             ORDER BY json_extract(kind_json, '$.series.id') ASC LIMIT 1",
        )
        .unwrap();
    let details = plan
        .query_map([1_i64], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        details
            .iter()
            .any(|detail| detail.contains("agenturm_metric_series_points")),
        "metric catalog series seek lost its index plan: {details:?}"
    );
    assert!(
        details.iter().all(|detail| !detail.contains("TEMP B-TREE")),
        "metric catalog series seek requires an unbounded sort: {details:?}"
    );
    let mut point_plan = fixture
        .compact
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT json_extract(kind_json, '$.series')
             FROM agenturm_observations INDEXED BY agenturm_metric_series_points
             WHERE source_key = ?1 AND kind_code = 13
               AND json_extract(kind_json, '$.series.id') = ?2
             ORDER BY observed_at_unix_ns DESC, event_id DESC
             LIMIT 64",
        )
        .unwrap();
    let point_details = point_plan
        .query_map(
            params![
                1_i64,
                "0000000000000000000000000000000000000000000000000000000000000000"
            ],
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        point_details
            .iter()
            .any(|detail| detail.contains("agenturm_metric_series_points")),
        "metric point page lost its index plan: {point_details:?}"
    );
    assert!(
        point_details
            .iter()
            .all(|detail| !detail.contains("TEMP B-TREE")),
        "metric point page requires an unbounded sort: {point_details:?}"
    );
}

#[test]
fn v2_c09_metric_catalog_work_budget_fails_closed_after_ceiling() {
    let mut fixture = PairFixture::open("metric-catalog-budget");
    let source = ExtensionId::parse(OTLP_METRIC).unwrap();
    let before = MetricHistoryQuery::Series {
        source_id: Some(source.clone()),
        snapshot_id: None,
        after: None,
        search: None,
        limit: 1,
    };
    let MetricHistoryPage::Series { snapshot_id, .. } =
        query_metric_history(&fixture.compact, &before, None).unwrap()
    else {
        panic!("series page");
    };

    let total = 65_537usize;
    for (batch_index, start) in (0..total).step_by(1_024).enumerate() {
        let observations = (start..(start + 1_024).min(total))
            .map(|index| {
                metric_point(
                    OTLP_METRIC,
                    &"a".repeat(64),
                    "catalog-budget",
                    "agenturm-test",
                    index as u64 + 1,
                    index as i64,
                    None,
                )
            })
            .collect::<Vec<_>>();
        fixture.next_request += 1;
        let next_cursor = format!("metric-budget-cursor-{batch_index}");
        let batch = ObservationBatch {
            request_id: format!("metric-budget-request-{batch_index}"),
            source_id: OTLP_METRIC.to_owned(),
            expected_cursor: fixture.cursors.get(OTLP_METRIC).cloned(),
            next_cursor: next_cursor.clone(),
            observations,
        };
        assert!(matches!(
            v2_admission::admit_compact_batch(&mut fixture.compact, &batch).unwrap(),
            AdmissionOutcome::Committed { .. }
        ));
        fixture.cursors.insert(OTLP_METRIC.to_owned(), next_cursor);
    }

    let query = MetricHistoryQuery::Series {
        source_id: Some(source),
        snapshot_id: Some(snapshot_id),
        after: None,
        search: None,
        limit: 1,
    };
    let mut work = super::v2_projection_metric::MetricCatalogWork::default();
    assert!(matches!(
        super::v2_projection_metric::query_metric_history_with_work(
            &fixture.compact,
            &query,
            None,
            &mut work,
        ),
        Err(StoreError::Invalid(
            "metric catalog exceeds its bounded point work budget; narrow the query"
        ))
    ));
    assert_eq!(work.point_rows, 65_536);
    assert!(work.sqlite_vm_steps < 5_000_000);
}

#[test]
fn v2_c09_trace_scope_candidate_work_is_bounded() {
    let mut fixture = PairFixture::open("trace-membership-work");
    let trace_id = "a".repeat(32);
    let total = 1_100usize;
    let observations = (0..total)
        .map(|index| {
            let span_id = format!("{:016x}", index + 1);
            stored_row(
                &format!("otlp:{trace_id}:{span_id}"),
                0,
                Some("trace-work-session"),
                None,
                None,
                None,
                10 * DAY_NS + index as u64 + 1,
                StoredKind::TraceSpan(TraceSpan {
                    trace_id: trace_id.clone(),
                    span_id,
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: 10 * DAY_NS + index as u64,
                    status: TraceStatus::Ok,
                }),
            )
        })
        .collect();
    fixture.commit_source(OTLP_METRIC, observations);

    let query = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(OTLP_METRIC).unwrap()),
        session_id: Some("trace-work-session".into()),
        snapshot_id: None,
        end_unix_ns: 11 * DAY_NS,
    };
    let mut work = super::v2_projection_usage::UsageProjectionWork::default();
    let compact = super::v2_projection_usage::query_usage_history_with_work(
        &fixture.compact,
        &query,
        None,
        &mut work,
    )
    .unwrap();
    let v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    assert_eq!(compact, v1, "oversized trace keeps V1 partial totals");
    assert!(v1.scan_limited);
    assert!(work.trace_member_candidates >= total);
    assert!(work.trace_member_candidates <= 2 * total);
    assert!(
        work.trace_member_vm_steps < 250_000,
        "trace membership projection used {} SQLite VM steps",
        work.trace_member_vm_steps
    );
}

#[test]
fn v2_c09_trace_usage_revision_watermark_parity() {
    let mut fixture = PairFixture::open("trace-usage-revision-watermark");
    let trace_id = "d".repeat(32);
    let span_id = "e".repeat(16);
    let at = 10 * DAY_NS + 77;
    let end = 10 * DAY_NS + 100_000;
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &trace_id,
            &span_id,
            "trace-revision-session",
            None,
            None,
            None,
            at,
            TraceStatus::Ok,
            [Some(19), Some(4), None, None, None, Some(23)],
            None,
            Some((false, false)),
        ),
    );
    let query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: None,
        end_unix_ns: end,
    };
    let before_v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let before_v2 = query_usage_history(&fixture.compact, &query, None).unwrap();
    assert_eq!(before_v2, before_v1);

    fixture.commit_source(
        OTLP,
        vec![stored_row(
            &format!("otlp:{trace_id}:{span_id}"),
            1,
            Some("trace-revision-session"),
            None,
            None,
            None,
            at,
            StoredKind::TraceSpan(TraceSpan {
                trace_id: trace_id.clone(),
                span_id: span_id.clone(),
                parent_span_id: None,
                target_source_id: None,
                target_operation_id: None,
                started_at_unix_ns: at - 1,
                status: TraceStatus::Error,
            }),
        )],
    );
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &trace_id,
            &"a".repeat(16),
            "trace-revision-session",
            None,
            None,
            None,
            at + 1,
            TraceStatus::Ok,
            [Some(3), None, None, None, None, None],
            None,
            Some((false, false)),
        ),
    );

    let current_v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let current_v2 = query_usage_history(&fixture.compact, &query, None).unwrap();
    assert_eq!(current_v2, current_v1, "revision 1 is not trace membership");
    assert_eq!(
        current_v2.days[6].traces.tokens.input_tokens.as_deref(),
        Some("22"),
        "current reads include the new revision-0 span but not the correction"
    );

    let pinned = UsageHistoryQuery {
        snapshot_id: Some(before_v2.snapshot_id),
        ..query
    };
    assert_eq!(
        query_usage_history(&fixture.compact, &pinned, None).unwrap(),
        fixture.v1.query_usage_history(&pinned, None).unwrap(),
        "pinned membership excludes the corrected span row",
    );
}

#[test]
fn v2_c09_trace_membership_filters_scope_before_result_limit() {
    let mut fixture = PairFixture::open("trace-membership-scope-limit");
    let trace_id = "9".repeat(32);
    let day = 10 * DAY_NS;
    let decoys = (0..1_025usize)
        .map(|index| {
            let span_id = format!("{:016x}", index + 1);
            stored_row(
                &format!("otlp:{trace_id}:{span_id}"),
                0,
                Some("other-session"),
                None,
                None,
                None,
                day + index as u64 + 1,
                StoredKind::TraceSpan(TraceSpan {
                    trace_id: trace_id.clone(),
                    span_id,
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: day + index as u64,
                    status: TraceStatus::Ok,
                }),
            )
        })
        .collect();
    fixture.commit_source(OTLP, decoys);
    let matching_span = "f".repeat(16);
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &trace_id,
            &matching_span,
            "wanted-session",
            None,
            None,
            None,
            day + 2_000,
            TraceStatus::Ok,
            [Some(7), None, None, None, None, None],
            None,
            Some((false, false)),
        ),
    );
    let query = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(OTLP).unwrap()),
        session_id: Some("wanted-session".into()),
        snapshot_id: None,
        end_unix_ns: day + 100_000,
    };
    let v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let mut work = super::v2_projection_usage::UsageProjectionWork::default();
    let v2 = super::v2_projection_usage::query_usage_history_with_work(
        &fixture.compact,
        &query,
        None,
        &mut work,
    )
    .unwrap();
    assert_eq!(
        v2, v1,
        "scope-filtered membership must retain the matching span"
    );
    assert_eq!(v2.days[6].traces.traces, 1);
    assert_eq!(v2.days[6].traces.tokens.reports, 1);
    assert_eq!(
        work.trace_member_candidates,
        2 * (1_025 + 1),
        "later-span and membership scans should account for their bounded index reads"
    );
}

#[test]
fn v2_c09_cross_source_trace_anchor_work_is_bounded_and_indexed() {
    let mut fixture = PairFixture::open("trace-anchor-work");
    let day = 10 * DAY_NS;
    let mut remaining = 16_385usize;
    let mut index = 0usize;
    while remaining > 0 {
        let count = remaining.min(1_024);
        let rows = (index..index + count)
            .map(|ordinal| {
                let turn = format!("decoy-turn-{ordinal:05}");
                let worker = format!("decoy-worker-{ordinal:05}");
                stored_row(
                    &format!("anchor-decoy-{ordinal:05}"),
                    0,
                    Some("anchor-budget-session"),
                    Some(&worker),
                    Some(&turn),
                    None,
                    day + ordinal as u64 + 1,
                    StoredKind::Activity {
                        category: "work".into(),
                    },
                )
            })
            .collect();
        fixture.commit_source(HARNESS_A, rows);
        index += count;
        remaining -= count;
    }
    fixture.commit_source(
        HARNESS_A,
        vec![stored_row(
            "anchor-match-after-budget",
            0,
            Some("anchor-budget-session"),
            Some("target-worker"),
            Some("target-turn"),
            None,
            day + 20_000,
            StoredKind::Activity {
                category: "work".into(),
            },
        )],
    );
    let trace_id = "f".repeat(32);
    let span_id = "1".repeat(16);
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &trace_id,
            &span_id,
            "anchor-budget-session",
            Some("target-worker"),
            Some("target-turn"),
            Some(HARNESS_A),
            day + 30_000,
            TraceStatus::Ok,
            [None; 6],
            None,
            None,
        ),
    );

    let query = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(HARNESS_A).unwrap()),
        session_id: Some("anchor-budget-session".into()),
        snapshot_id: None,
        end_unix_ns: day + 100_000,
    };
    let v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    assert_eq!(v1.days[6].traces.traces, 1);
    let mut work = super::v2_projection_usage::UsageProjectionWork::default();
    let v2 = super::v2_projection_usage::query_usage_history_with_work(
        &fixture.compact,
        &query,
        None,
        &mut work,
    )
    .unwrap();
    assert!(v2.scan_limited);
    assert!(v2.days.iter().all(|day| day.traces.traces == 0));
    assert_eq!(work.scope_anchor_candidates, 16_385);
    assert_eq!(work.structural_candidates, 0);
    assert!(
        work.scope_anchor_candidates + work.structural_candidates
            <= super::v2_projection_usage::MAX_STRUCTURAL_SCAN_ROWS + 1
    );
    assert!(work.scope_anchor_vm_steps < 500_000);

    let (source_key, session_key): (i64, i64) = fixture
        .compact
        .query_row(
            "SELECT source_key,
                    (SELECT session_key FROM agenturm_v2_session_keys
                     WHERE source_key=agenturm_v2_source_keys.source_key
                       AND session_id=?2)
             FROM agenturm_v2_source_keys WHERE source_id=?1",
            params![HARNESS_A.as_bytes(), "anchor-budget-session".as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let anchor_plan = fixture
        .compact
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT scope, history_sequence, kind_code, turn_id, worker_id
             FROM agenturm_observations INDEXED BY agenturm_observations_by_session
             WHERE session_key=?1 AND source_key=?2 LIMIT ?3",
        )
        .unwrap()
        .query_map(params![session_key, source_key, 16_385], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        anchor_plan
            .iter()
            .any(|detail| detail.contains("agenturm_observations_by_session")),
        "anchor scan must use the session index: {anchor_plan:?}"
    );
    assert!(
        anchor_plan
            .iter()
            .all(|detail| !detail.contains("TEMP B-TREE")),
        "bounded anchor scan must not sort: {anchor_plan:?}"
    );
    let trace_source_key: i64 = fixture
        .compact
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id=?1",
            params![OTLP.as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    let trace_plan = fixture
        .compact
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT event_id FROM agenturm_observations INDEXED BY agenturm_observations_by_trace
             WHERE source_key=?1 AND scope='session' AND kind_code=26
               AND json_extract(kind_json, '$.trace_id')=?2 LIMIT ?3",
        )
        .unwrap()
        .query_map(params![trace_source_key, trace_id, 16_385], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        trace_plan
            .iter()
            .any(|detail| detail.contains("agenturm_observations_by_trace")),
        "trace scan must use the trace index: {trace_plan:?}"
    );
    assert!(
        trace_plan
            .iter()
            .all(|detail| !detail.contains("TEMP B-TREE")),
        "bounded trace scan must not sort: {trace_plan:?}"
    );
}

#[test]
fn v2_c09_cross_source_log_anchor_work_is_bounded_and_scope_safe() {
    let mut fixture = PairFixture::open("log-anchor-work");
    let day = 10 * DAY_NS;
    let session = "log-anchor-budget-session";
    let known_turn = "known-log-turn";
    let known_worker = "known-log-worker";
    fixture.commit_source(
        HARNESS_A,
        vec![stored_row(
            "log-anchor-known",
            0,
            Some(session),
            Some(known_worker),
            Some(known_turn),
            None,
            day + 1,
            StoredKind::Activity {
                category: "work".into(),
            },
        )],
    );
    let make_log = |index: u64, turn: &str, worker: &str, at: u64, input: u64| {
        stored_row(
            &format!("otlp-log:{index:064x}"),
            0,
            Some(session),
            Some(worker),
            Some(turn),
            None,
            at,
            StoredKind::OtlpActivityLog(OtlpActivityLog {
                reported_error: false,
                target_source_id: Some(HARNESS_A.to_owned()),
                usage: Some(LogTokenUsage {
                    input_tokens: Some(input),
                    output_tokens: None,
                    cache_read_input_tokens: None,
                    cache_write_input_tokens: None,
                    reasoning_output_tokens: None,
                    total_tokens: None,
                }),
                cost: None,
            }),
        )
    };
    fixture.commit_source(
        OTLP,
        vec![
            make_log(1, known_turn, known_worker, day + 30_000, 1),
            make_log(
                2,
                "missing-log-turn",
                "missing-log-worker",
                day + 31_000,
                100,
            ),
        ],
    );
    let query = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(HARNESS_A).unwrap()),
        session_id: Some(session.to_owned()),
        snapshot_id: None,
        end_unix_ns: day + 100_000,
    };
    let initial_v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let initial_v2 = query_usage_history(&fixture.compact, &query, None).unwrap();
    assert_eq!(initial_v2, initial_v1, "in-budget log scope matches V1");
    let initial_logs = initial_v2.days[6].logs.as_ref().expect("known log");
    assert_eq!(initial_logs.logs, 1);
    assert_eq!(initial_logs.tokens.input_tokens.as_deref(), Some("1"));
    assert!(!initial_v2.scan_limited);

    let mut remaining = 16_384usize;
    let mut ordinal = 0usize;
    while remaining > 0 {
        let count = remaining.min(1_024);
        let rows = (ordinal..ordinal + count)
            .map(|index| {
                let turn = format!("decoy-log-turn-{index:05}");
                let worker = format!("decoy-log-worker-{index:05}");
                stored_row(
                    &format!("log-anchor-decoy-{index:05}"),
                    0,
                    Some(session),
                    Some(&worker),
                    Some(&turn),
                    None,
                    day + 100 + index as u64,
                    StoredKind::Activity {
                        category: "work".into(),
                    },
                )
            })
            .collect();
        fixture.commit_source(HARNESS_A, rows);
        ordinal += count;
        remaining -= count;
    }
    fixture.commit_source(
        HARNESS_A,
        vec![stored_row(
            "log-anchor-late",
            0,
            Some(session),
            Some("late-log-worker"),
            Some("late-log-turn"),
            None,
            day + 20_000,
            StoredKind::Activity {
                category: "work".into(),
            },
        )],
    );
    fixture.commit_source(
        OTLP,
        vec![make_log(
            3,
            "late-log-turn",
            "late-log-worker",
            day + 32_000,
            30,
        )],
    );

    let latest_v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let mut work = super::v2_projection_usage::UsageProjectionWork::default();
    let latest_v2 = super::v2_projection_usage::query_usage_history_with_work(
        &fixture.compact,
        &query,
        None,
        &mut work,
    )
    .unwrap();
    assert!(latest_v1.days[6].logs.is_some());
    assert_eq!(latest_v1.days[6].logs.as_ref().unwrap().logs, 2);
    assert!(latest_v2.scan_limited, "late anchor coverage is partial");
    let logs = latest_v2.days[6]
        .logs
        .as_ref()
        .expect("proven anchored log");
    assert_eq!(
        logs.logs, 1,
        "missing and out-of-budget anchors do not leak"
    );
    assert_eq!(
        logs.tokens.input_tokens.as_deref(),
        Some("1"),
        "unanchored token reports are not included"
    );
    assert_eq!(
        latest_v2.days[6].combined.tokens.input_tokens.as_deref(),
        Some("1"),
        "combined usage includes only the proven anchor"
    );
    assert_eq!(work.scope_anchor_candidates, 16_385);
    assert_eq!(work.activity_log_candidates, 16_385);
    assert_eq!(work.activity_log_rows_examined, 3);
    assert!(work.scope_anchor_vm_steps < 500_000);
    assert!(work.activity_log_vm_steps < 2_000_000);

    let log_plan = fixture
        .compact
        .prepare(
            "EXPLAIN QUERY PLAN
             WITH candidates AS MATERIALIZED (
                 SELECT o.source_key, o.event_id, o.revision, o.observed_at_unix_ns
                 FROM agenturm_observations AS o
                      INDEXED BY agenturm_observations_by_time
                 WHERE o.observed_at_unix_ns >= ?1 AND o.observed_at_unix_ns < ?2
                 ORDER BY o.observed_at_unix_ns DESC, o.source_key DESC,
                          o.event_id DESC, o.revision DESC
                 LIMIT ?3
             )
             SELECT o.observed_at_unix_ns
             FROM candidates AS c
             JOIN agenturm_observations AS o
               ON o.source_key = c.source_key AND o.event_id = c.event_id
                  AND o.revision = c.revision
             JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
             LEFT JOIN agenturm_v2_session_keys AS ss
               ON ss.session_key = o.session_key AND ss.source_key = o.source_key
             WHERE o.scope = 'session' AND o.kind_code = 15 AND o.revision = 0
               AND substr(CAST(s.source_id AS TEXT), 1, 5) = 'otlp.'
               AND json_extract(o.kind_json, '$.kind') = 'otlp_activity_log'
               AND o.history_sequence <= ?7 AND ss.session_id = ?4
               AND (s.source_id = ?5 OR
                    json_extract(o.kind_json, '$.target_source_id') = ?6)
               AND NOT EXISTS (
                   SELECT 1 FROM agenturm_observations AS t
                   WHERE t.scope = 'session' AND t.source_key = o.source_key
                     AND t.session_key = o.session_key AND t.kind_code = 26
                     AND t.revision = 0 AND t.history_sequence <= ?7
                     AND t.event_id = 'otlp:' ||
                         json_extract(t.kind_json, '$.trace_id') || ':' ||
                         json_extract(t.kind_json, '$.span_id')
                     AND json_extract(t.kind_json, '$.target_source_id')
                         IS json_extract(o.kind_json, '$.target_source_id')
               )",
        )
        .unwrap()
        .query_map(
            params![
                day as i64,
                (day + 100_000) as i64,
                16_384,
                session.as_bytes(),
                HARNESS_A.as_bytes(),
                HARNESS_A,
                i64::MAX
            ],
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        log_plan
            .iter()
            .any(|detail| detail.contains("agenturm_observations_by_time")),
        "bounded log candidates must use the time index: {log_plan:?}"
    );
    assert!(
        log_plan
            .iter()
            .all(|detail| !detail.contains("TEMP B-TREE")),
        "bounded log scan must not sort: {log_plan:?}"
    );
    assert!(
        log_plan
            .iter()
            .all(|detail| !detail.contains("agenturm_observations_by_session")),
        "log scoping must not perform a correlated native-anchor session scan: {log_plan:?}"
    );
}

#[test]
fn v2_c09_eval_parity() {
    let mut fixture = PairFixture::open("eval-parity");
    let trace1 = "1".repeat(32);
    let trace2 = "2".repeat(32);
    let trace3 = "3".repeat(32);
    let span = "a".repeat(16);
    fixture.commit_source(
        OTLP,
        vec![
            stored_row(
                &format!("otlp:{trace1}:{span}"),
                0,
                Some("eval-session"),
                None,
                None,
                None,
                10,
                StoredKind::TraceSpan(TraceSpan {
                    trace_id: trace1.clone(),
                    span_id: span.clone(),
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: 1,
                    status: TraceStatus::Ok,
                }),
            ),
            stored_row(
                &format!("otlp:{trace2}:{span}"),
                0,
                Some("eval-session"),
                None,
                None,
                None,
                11,
                StoredKind::TraceSpan(TraceSpan {
                    trace_id: trace2.clone(),
                    span_id: span.clone(),
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: 1,
                    status: TraceStatus::Error,
                }),
            ),
            stored_row(
                &format!("otlp:{trace3}:{span}"),
                0,
                Some("eval-session"),
                None,
                None,
                None,
                12,
                StoredKind::TraceSpan(TraceSpan {
                    trace_id: trace3.clone(),
                    span_id: span.clone(),
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: 1,
                    status: TraceStatus::Ok,
                }),
            ),
        ],
    );
    let otlp = ExtensionId::parse(OTLP).unwrap();
    let outcome = |trace: &str, passed: bool, task: &str| EvalOutcome {
        trace_id: trace.into(),
        passed,
        task_id: Some(task.into()),
        provider_model: None,
        scores: Vec::new(),
    };
    let initial = vec![
        outcome(&trace1, false, "task-one"),
        outcome(&trace2, true, "task-two"),
        outcome(&trace3, false, "task-three"),
    ];
    let v1_report = fixture.v1.import_eval_outcomes(&otlp, &initial).unwrap();
    let v2_report = import_eval_outcomes(&mut fixture.compact, &otlp, &initial).unwrap();
    assert_eq!(v1_report, v2_report);
    assert_eq!(v2_report.inserted, 3);
    let inventory_query = crate::eval_inventory::EvalInventoryQuery {
        source_ids: vec![otlp.clone()],
    };
    let v1_inventory = fixture.v1.query_eval_inventory(&inventory_query).unwrap();
    let v2_inventory = query_eval_inventory(&fixture.compact, &inventory_query).unwrap();
    assert_eq!(v2_inventory, v1_inventory);
    assert_eq!(v2_inventory.outcomes.len(), 3);

    let compare_page = |fixture: &PairFixture, query: &EvalQuery| {
        let v1 = fixture.v1.query_eval_outcomes(&otlp, query).unwrap();
        let v2 = query_eval_outcomes(&fixture.compact, &otlp, query).unwrap();
        assert_eq!(v2, v1);
        v2
    };
    // Latest pages ordered by trace ID.
    let mut after = None;
    let mut latest = Vec::new();
    for _ in 0..10 {
        let query = EvalQuery::Latest {
            after_trace_id: after.clone(),
            limit: 1,
        };
        let page = compare_page(&fixture, &query);
        let next = page.next_trace_id.clone();
        latest.extend(page.outcomes.clone());
        if let Some(next) = next {
            after = Some(next);
        } else {
            break;
        }
    }
    assert_eq!(latest.len(), 3);
    assert_eq!(
        latest
            .iter()
            .map(|row| row.outcome.trace_id.clone())
            .collect::<Vec<_>>(),
        vec![trace1.clone(), trace2.clone(), trace3.clone()]
    );

    // Correction: latest revision wins, history keeps both revisions.
    let corrected = outcome(&trace1, true, "task-one-corrected");
    let v1_report = fixture
        .v1
        .import_eval_outcomes(&otlp, std::slice::from_ref(&corrected))
        .unwrap();
    let v2_report = import_eval_outcomes(
        &mut fixture.compact,
        &otlp,
        std::slice::from_ref(&corrected),
    )
    .unwrap();
    assert_eq!(v1_report, v2_report);
    assert_eq!(v2_report.corrected, 1);
    let latest_one = compare_page(
        &fixture,
        &EvalQuery::Latest {
            after_trace_id: None,
            limit: 1,
        },
    );
    assert_eq!(latest_one.outcomes.len(), 1);
    assert_eq!(latest_one.outcomes[0].revision, 2);
    assert_eq!(latest_one.outcomes[0].outcome, corrected);
    let v1_inventory = fixture.v1.query_eval_inventory(&inventory_query).unwrap();
    let v2_inventory = query_eval_inventory(&fixture.compact, &inventory_query).unwrap();
    assert_eq!(v2_inventory, v1_inventory);
    let corrected_inventory = v2_inventory
        .outcomes
        .iter()
        .find(|row| row.outcome.trace_id == trace1)
        .expect("corrected inventory row");
    assert_eq!(corrected_inventory.revision, 2);
    assert_eq!(corrected_inventory.outcome, corrected);

    let history_first = compare_page(
        &fixture,
        &EvalQuery::History {
            trace_id: trace1.clone(),
            before_revision: None,
            limit: 1,
        },
    );
    assert_eq!(history_first.outcomes[0].revision, 2);
    assert_eq!(history_first.next_before_revision, Some(2));
    let history_older = compare_page(
        &fixture,
        &EvalQuery::History {
            trace_id: trace1.clone(),
            before_revision: Some(2),
            limit: 1,
        },
    );
    assert_eq!(history_older.outcomes[0].revision, 1);
    assert_eq!(history_older.next_before_revision, None);

    let v1_point = fixture.v1.eval_outcome(&otlp, &trace1).unwrap();
    let v2_point = eval_outcome(&fixture.compact, &otlp, &trace1).unwrap();
    assert_eq!(v2_point, v1_point);
    assert_eq!(v2_point.unwrap().revision, 2);
    let missing_trace = "f".repeat(32);
    assert_eq!(
        fixture.v1.eval_outcome(&otlp, &missing_trace).unwrap(),
        None
    );
    assert_eq!(
        eval_outcome(&fixture.compact, &otlp, &missing_trace).unwrap(),
        None
    );

    // Selected evaluation view pins trace evidence and still reads current metadata.
    let evidence_snapshot = fixture
        .v1
        .query_observations(&ObservationQuery::latest(1))
        .unwrap()
        .snapshot_id;
    let selected_query = SelectedEvalQuery {
        trace_id: trace1.clone(),
        evidence_snapshot,
        view: EvalQuery::History {
            trace_id: trace1.clone(),
            before_revision: None,
            limit: 8,
        },
    };
    let v1_selected = fixture
        .v1
        .query_selected_eval_outcomes(&otlp, &selected_query)
        .unwrap();
    let v2_selected =
        query_selected_eval_outcomes(&fixture.compact, &otlp, &selected_query).unwrap();
    assert_eq!(v2_selected, v1_selected);
    assert_eq!(v2_selected.as_ref().unwrap().current_revision, Some(2));
    let selected_missing = SelectedEvalQuery {
        trace_id: missing_trace.clone(),
        evidence_snapshot,
        view: EvalQuery::Latest {
            after_trace_id: None,
            limit: 8,
        },
    };
    assert_eq!(
        fixture
            .v1
            .query_selected_eval_outcomes(&otlp, &selected_missing)
            .unwrap(),
        None
    );
    assert_eq!(
        query_selected_eval_outcomes(&fixture.compact, &otlp, &selected_missing).unwrap(),
        None
    );

    // Invalid scopes match the V1 public contract.
    for invalid in [
        EvalQuery::Latest {
            after_trace_id: Some("bad".into()),
            limit: 1,
        },
        EvalQuery::Latest {
            after_trace_id: None,
            limit: 0,
        },
        EvalQuery::Latest {
            after_trace_id: None,
            limit: 257,
        },
        EvalQuery::History {
            trace_id: trace1.clone(),
            before_revision: Some(0),
            limit: 1,
        },
    ] {
        assert!(query_eval_outcomes(&fixture.compact, &otlp, &invalid).is_err());
        assert!(fixture.v1.query_eval_outcomes(&otlp, &invalid).is_err());
    }
    let non_otlp = ExtensionId::parse(HARNESS_A).unwrap();
    assert!(
        query_eval_outcomes(
            &fixture.compact,
            &non_otlp,
            &EvalQuery::Latest {
                after_trace_id: None,
                limit: 1
            }
        )
        .is_err()
    );
    assert!(
        fixture
            .v1
            .query_eval_outcomes(
                &non_otlp,
                &EvalQuery::Latest {
                    after_trace_id: None,
                    limit: 1
                }
            )
            .is_err()
    );
    assert!(
        query_selected_eval_outcomes(
            &fixture.compact,
            &otlp,
            &SelectedEvalQuery {
                trace_id: trace1.clone(),
                evidence_snapshot,
                view: EvalQuery::History {
                    trace_id: trace2.clone(),
                    before_revision: None,
                    limit: 1
                }
            }
        )
        .is_err()
    );

    // Withheld (NULL) outcome payloads are omitted consistently.
    fixture
        .v1
        .connection
        .execute(
            "UPDATE agenturm_eval_outcomes SET outcome_json=NULL WHERE trace_source_id=?1 AND trace_id=?2",
            params![OTLP, trace2],
        )
        .unwrap();
    fixture
        .compact
        .execute(
            "UPDATE agenturm_eval_outcomes SET outcome_json=NULL WHERE trace_source_id=?1 AND trace_id=?2",
            params![OTLP, trace2],
        )
        .unwrap();
    let latest_after_withheld = compare_page(
        &fixture,
        &EvalQuery::Latest {
            after_trace_id: None,
            limit: 8,
        },
    );
    assert_eq!(latest_after_withheld.outcomes.len(), 2);
    assert!(
        latest_after_withheld
            .outcomes
            .iter()
            .all(|row| row.outcome.trace_id != trace2)
    );
    assert_eq!(fixture.v1.eval_outcome(&otlp, &trace2).unwrap(), None);
    assert_eq!(
        eval_outcome(&fixture.compact, &otlp, &trace2).unwrap(),
        None
    );

    // Malformed stored metadata fails closed in both implementations.
    fixture
        .v1
        .connection
        .execute(
            "UPDATE agenturm_eval_outcomes SET outcome_json='{bad' WHERE trace_source_id=?1 AND trace_id=?2",
            params![OTLP, trace3],
        )
        .unwrap();
    fixture
        .compact
        .execute(
            "UPDATE agenturm_eval_outcomes SET outcome_json='{bad' WHERE trace_source_id=?1 AND trace_id=?2",
            params![OTLP, trace3],
        )
        .unwrap();
    assert!(
        query_eval_outcomes(
            &fixture.compact,
            &otlp,
            &EvalQuery::Latest {
                after_trace_id: None,
                limit: 8
            }
        )
        .is_err()
    );
    assert!(
        fixture
            .v1
            .query_eval_outcomes(
                &otlp,
                &EvalQuery::Latest {
                    after_trace_id: None,
                    limit: 8
                }
            )
            .is_err()
    );
    assert!(matches!(
        eval_outcome(&fixture.compact, &otlp, &trace3),
        Err(StoreError::Invalid("stored evaluation metadata is invalid"))
    ));
    assert!(matches!(
        fixture.v1.eval_outcome(&otlp, &trace3),
        Err(StoreError::Invalid("stored evaluation metadata is invalid"))
    ));
}

#[test]
fn v2_c09_retention() {
    let mut fixture = PairFixture::open("retention");
    let day0 = 4 * DAY_NS;
    let day6 = 10 * DAY_NS;
    let old_trace = "6".repeat(32);
    let newer_trace = "7".repeat(32);
    let span = "6".repeat(16);
    fixture.commit_source(
        HARNESS_A,
        vec![
            stored_row(
                "old-usage",
                0,
                Some("ret-session"),
                None,
                None,
                None,
                day0 + 10,
                usage_kind(Some(6), None, None),
            ),
            stored_row(
                "old-life",
                0,
                Some("ret-session"),
                None,
                Some("ret-turn"),
                None,
                day0 + 11,
                StoredKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            ),
            stored_row(
                "new-usage",
                0,
                Some("ret-session"),
                None,
                None,
                None,
                day6 + 10,
                usage_kind(Some(9), None, None),
            ),
            stored_row(
                "new-life",
                0,
                Some("ret-session"),
                None,
                Some("ret-turn"),
                None,
                day6 + 11,
                StoredKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ],
    );
    fixture.commit_source(
        OTLP,
        vec![
            stored_row(
                &format!("otlp:{old_trace}:{span}"),
                0,
                Some("ret-session"),
                None,
                None,
                None,
                day0 + 10,
                StoredKind::TraceSpan(TraceSpan {
                    trace_id: old_trace.clone(),
                    span_id: span.clone(),
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: 1,
                    status: TraceStatus::Ok,
                }),
            ),
            stored_row(
                &format!("otlp:{newer_trace}:{span}"),
                0,
                Some("ret-session"),
                None,
                None,
                None,
                day6 + 10,
                StoredKind::TraceSpan(TraceSpan {
                    trace_id: newer_trace.clone(),
                    span_id: span.clone(),
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: 1,
                    status: TraceStatus::Ok,
                }),
            ),
        ],
    );
    let otlp = ExtensionId::parse(OTLP).unwrap();
    let outcomes = [
        EvalOutcome {
            trace_id: old_trace.clone(),
            passed: false,
            task_id: Some("old-task".into()),
            provider_model: None,
            scores: Vec::new(),
        },
        EvalOutcome {
            trace_id: newer_trace.clone(),
            passed: true,
            task_id: Some("new-task".into()),
            provider_model: None,
            scores: Vec::new(),
        },
    ];
    assert_eq!(
        fixture.v1.import_eval_outcomes(&otlp, &outcomes).unwrap(),
        import_eval_outcomes(&mut fixture.compact, &otlp, &outcomes).unwrap()
    );
    let usage_query = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(HARNESS_A).unwrap()),
        session_id: Some("ret-session".into()),
        snapshot_id: None,
        end_unix_ns: day6 + 100,
    };
    let initial_usage = fixture.v1.query_usage_history(&usage_query, None).unwrap();
    assert_eq!(
        query_usage_history(&fixture.compact, &usage_query, None).unwrap(),
        initial_usage
    );
    let old_snapshot = initial_usage.snapshot_id;
    let cutoff = 5 * DAY_NS;
    let v1_prune = fixture.v1.prune_observations_before(cutoff).unwrap();
    compact_prune_before(&fixture.compact, cutoff).unwrap();
    assert!(v1_prune.removed_observations >= 2);

    let retained_usage = fixture.v1.query_usage_history(&usage_query, None).unwrap();
    let v2_usage = query_usage_history(&fixture.compact, &usage_query, None).unwrap();
    assert_eq!(v2_usage, retained_usage);
    assert_eq!(v2_usage.retention_cutoff_unix_ns, cutoff);
    assert!(v2_usage.days[0].retention_partial);
    assert_eq!(v2_usage.days[0].native.input_tokens, None);
    assert_eq!(v2_usage.days[6].native.input_tokens.as_deref(), Some("9"));

    let projection_query = ObservationQuery {
        harness_id: Some(HARNESS_A.into()),
        session_id: Some("ret-session".into()),
        snapshot_id: None,
        before: None,
        limit: 64,
    };
    let v1_work = fixture
        .v1
        .query_projected_history(
            &projection_query,
            &HistoryProjection::WorkLog,
            None,
            None,
            None,
        )
        .unwrap();
    let v2_work = query_projected_history(
        &fixture.compact,
        &projection_query,
        &HistoryProjection::WorkLog,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(v2_work, v1_work);
    assert_eq!(v2_work.observations.len(), 1);
    assert!(
        v2_work
            .observations
            .iter()
            .all(|row| row.event_id == "new-life")
    );

    let old_projection = ObservationQuery {
        snapshot_id: Some(old_snapshot),
        ..projection_query.clone()
    };
    let v1_error = fixture
        .v1
        .query_projected_history(
            &old_projection,
            &HistoryProjection::WorkLog,
            None,
            None,
            None,
        )
        .unwrap_err();
    let v2_error = query_projected_history(
        &fixture.compact,
        &old_projection,
        &HistoryProjection::WorkLog,
        None,
        None,
        None,
    )
    .unwrap_err();
    assert!(matches!(
        v1_error,
        StoreError::ExpiredHistorySnapshot { .. }
    ));
    assert!(matches!(
        v2_error,
        StoreError::ExpiredHistorySnapshot { .. }
    ));
    if let (
        StoreError::ExpiredHistorySnapshot {
            minimum_snapshot_id: left,
        },
        StoreError::ExpiredHistorySnapshot {
            minimum_snapshot_id: right,
        },
    ) = (&v1_error, &v2_error)
    {
        assert_eq!(right, left);
    }
    let v1_usage_error = fixture
        .v1
        .query_usage_history(
            &UsageHistoryQuery {
                snapshot_id: Some(old_snapshot),
                ..usage_query.clone()
            },
            None,
        )
        .unwrap_err();
    let v2_usage_error = query_usage_history(
        &fixture.compact,
        &UsageHistoryQuery {
            snapshot_id: Some(old_snapshot),
            ..usage_query.clone()
        },
        None,
    )
    .unwrap_err();
    assert!(matches!(
        v1_usage_error,
        StoreError::ExpiredHistorySnapshot { .. }
    ));
    assert!(matches!(
        v2_usage_error,
        StoreError::ExpiredHistorySnapshot { .. }
    ));

    // Evaluation outcomes for the pruned trace are withheld; the retained one
    // remains readable at the current snapshot.
    let old_outcome: Option<String> = fixture
        .v1
        .connection
        .query_row(
            "SELECT outcome_json FROM agenturm_eval_outcomes WHERE trace_source_id=?1 AND trace_id=?2",
            params![OTLP, old_trace],
            |row| row.get(0),
        )
        .unwrap();
    let v2_old_outcome: Option<String> = fixture
        .compact
        .query_row(
            "SELECT outcome_json FROM agenturm_eval_outcomes WHERE trace_source_id=?1 AND trace_id=?2",
            params![OTLP, old_trace],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(old_outcome, None);
    assert_eq!(v2_old_outcome, None);
    assert_eq!(fixture.v1.eval_outcome(&otlp, &old_trace).unwrap(), None);
    assert_eq!(
        eval_outcome(&fixture.compact, &otlp, &old_trace).unwrap(),
        None
    );
    let v1_eval = fixture
        .v1
        .query_eval_outcomes(
            &otlp,
            &EvalQuery::Latest {
                after_trace_id: None,
                limit: 8,
            },
        )
        .unwrap();
    let v2_eval = query_eval_outcomes(
        &fixture.compact,
        &otlp,
        &EvalQuery::Latest {
            after_trace_id: None,
            limit: 8,
        },
    )
    .unwrap();
    assert_eq!(v2_eval, v1_eval);
    assert_eq!(v2_eval.outcomes.len(), 1);
    assert_eq!(v2_eval.outcomes[0].outcome.trace_id, newer_trace);
    assert_eq!(
        fixture
            .v1
            .eval_outcome(&otlp, &newer_trace)
            .unwrap()
            .unwrap()
            .outcome
            .trace_id,
        newer_trace
    );
    assert_eq!(
        eval_outcome(&fixture.compact, &otlp, &newer_trace)
            .unwrap()
            .unwrap()
            .outcome
            .trace_id,
        newer_trace
    );
    let expired_selected = SelectedEvalQuery {
        trace_id: newer_trace.clone(),
        evidence_snapshot: old_snapshot,
        view: EvalQuery::Latest {
            after_trace_id: None,
            limit: 8,
        },
    };
    assert!(matches!(
        fixture
            .v1
            .query_selected_eval_outcomes(&otlp, &expired_selected),
        Err(StoreError::ExpiredHistorySnapshot { .. })
    ));
    assert!(matches!(
        query_selected_eval_outcomes(&fixture.compact, &otlp, &expired_selected),
        Err(StoreError::ExpiredHistorySnapshot { .. })
    ));
}

#[test]
fn v2_c09_linked_trace_paging() {
    let mut fixture = PairFixture::open("linked-paging");
    let trace = "8".repeat(32);
    let span_one = "1".repeat(16);
    let span_two = "2".repeat(16);
    let span_late = "3".repeat(16);
    let span_mcp_one = "4".repeat(16);
    let span_mcp_two = "5".repeat(16);
    fixture.commit_source(
        HARNESS_A,
        vec![
            stored_row(
                "anchor",
                0,
                Some("s"),
                None,
                Some("t1"),
                None,
                500,
                StoredKind::Activity {
                    category: "work".into(),
                },
            ),
            stored_row(
                "mcp-call",
                0,
                Some("s"),
                None,
                Some("t1"),
                Some("op1"),
                501,
                StoredKind::McpCall {
                    server: Some("server".into()),
                    tool: Some("read_file".into()),
                    method: McpMethod::ToolsCall,
                    duration_ns: Some(5),
                    result: "succeeded".into(),
                },
            ),
        ],
    );
    let mut first_batch = trace_fixture(
        OTLP,
        &trace,
        &span_one,
        "s",
        None,
        Some("t1"),
        Some(HARNESS_A),
        10,
        TraceStatus::Ok,
        [Some(3), None, None, None, None, None],
        Some(("USD", 100)),
        Some((false, false)),
    );
    first_batch.extend(trace_fixture(
        OTLP,
        &trace,
        &span_two,
        "s",
        None,
        Some("t1"),
        Some(HARNESS_A),
        20,
        TraceStatus::Ok,
        [Some(4), None, None, None, None, None],
        Some(("USD", 200)),
        Some((false, false)),
    ));
    fixture.commit_source(OTLP, first_batch);
    fixture.commit_source(
        OTLP,
        vec![stored_row(
            &format!("otlp-progress:{trace}"),
            0,
            Some("s"),
            None,
            Some("t1"),
            None,
            25,
            StoredKind::TraceProgress(TraceProgress {
                trace_id: trace.clone(),
                target_source_id: Some(HARNESS_A.into()),
                stage: "running".into(),
                percent_basis_points: Some(2500),
            }),
        )],
    );

    let standalone = |snapshot_id, before, limit| StandaloneTraceQuery {
        source_id: ExtensionId::parse(OTLP).unwrap(),
        session_id: "s".into(),
        trace_id: trace.clone(),
        worker_id: None,
        snapshot_id,
        before,
        limit,
    };
    let mut before = None;
    let mut snapshot = None;
    let mut first_page = None;
    let mut all = Vec::new();
    for page_index in 0..20 {
        let query = standalone(snapshot, before.clone(), 2);
        let v1 = fixture.v1.query_standalone_trace(&query, None).unwrap();
        let v2 = query_standalone_trace(&fixture.compact, &query, None).unwrap();
        assert_eq!(v2, v1, "standalone page {page_index}");
        if first_page.is_none() {
            first_page = Some(v2.clone());
        }
        all.extend(v2.observations.clone());
        if !v2.has_more {
            break;
        }
        before = v2.older_position();
        snapshot = Some(v2.snapshot_id);
    }
    assert_eq!(all.len(), 8);
    let pinned = first_page.unwrap();
    let pinned_snapshot = pinned.snapshot_id;
    // Append a newer span after pinning; old snapshot pages stay immutable.
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &trace,
            &span_late,
            "s",
            None,
            Some("t1"),
            Some(HARNESS_A),
            30,
            TraceStatus::Ok,
            [Some(5), None, None, None, None, None],
            None,
            None,
        ),
    );
    let pinned_next = standalone(Some(pinned_snapshot), pinned.older_position(), 2);
    assert_eq!(
        query_standalone_trace(&fixture.compact, &pinned_next, None).unwrap(),
        fixture
            .v1
            .query_standalone_trace(&pinned_next, None)
            .unwrap()
    );
    let latest_query = standalone(None, None, 64);
    let latest_v1 = fixture
        .v1
        .query_standalone_trace(&latest_query, None)
        .unwrap();
    let latest_v2 = query_standalone_trace(&fixture.compact, &latest_query, None).unwrap();
    assert_eq!(latest_v2, latest_v1);
    assert_eq!(latest_v2.observations.len(), 10);
    assert!(
        latest_v2
            .observations
            .iter()
            .any(|row| row.event_id == format!("otlp:{trace}:{span_late}"))
    );
    let denied = BTreeSet::from([ExtensionId::parse(OTLP_DENIED).unwrap()]);
    assert!(matches!(
        query_standalone_trace(&fixture.compact, &latest_query, Some(&denied)),
        Err(StoreError::Invalid("trace source is unavailable"))
    ));
    assert!(matches!(
        fixture
            .v1
            .query_standalone_trace(&latest_query, Some(&denied)),
        Err(StoreError::Invalid("trace source is unavailable"))
    ));
    let watermark = latest_v1.snapshot_id;
    let forged = standalone(
        Some(watermark),
        Some(agenturm_kernel::ObservationPosition {
            observed_at_unix_ns: 999,
            harness_id: OTLP.into(),
            event_id: "missing-event".into(),
            revision: 0,
            snapshot_id: watermark,
        }),
        2,
    );
    assert!(matches!(
        query_standalone_trace(&fixture.compact, &forged, None),
        Err(StoreError::Invalid(
            "trace cursor occurrence is outside the review scope"
        ))
    ));
    assert!(matches!(
        fixture.v1.query_standalone_trace(&forged, None),
        Err(StoreError::Invalid(
            "trace cursor occurrence is outside the review scope"
        ))
    ));
    let wrong_worker = StandaloneTraceQuery {
        worker_id: Some("other-worker".into()),
        ..standalone(None, None, 8)
    };
    assert_eq!(
        query_standalone_trace(&fixture.compact, &wrong_worker, None).unwrap(),
        fixture
            .v1
            .query_standalone_trace(&wrong_worker, None)
            .unwrap()
    );
    assert!(
        query_standalone_trace(&fixture.compact, &wrong_worker, None)
            .unwrap()
            .observations
            .is_empty()
    );

    // Resolve and review the exact linked turn across pages.
    let turn_query = TraceTurnQuery {
        harness_id: HARNESS_A.into(),
        session_id: "s".into(),
        trace_source_id: OTLP.into(),
        trace_id: trace.clone(),
        snapshot_id: None,
    };
    let resolved = resolve_trace_turn(&fixture.compact, &turn_query).unwrap();
    assert_eq!(
        resolved,
        fixture.v1.resolve_trace_turn(&turn_query).unwrap()
    );
    let resolved = resolved.expect("linked turn");
    assert_eq!(resolved.turn_id, "t1");
    let pinned_turn = TraceTurnQuery {
        snapshot_id: Some(pinned_snapshot),
        ..turn_query.clone()
    };
    assert_eq!(
        resolve_trace_turn(&fixture.compact, &pinned_turn).unwrap(),
        fixture.v1.resolve_trace_turn(&pinned_turn).unwrap()
    );
    let mut before = None;
    let mut snapshot = None;
    for page_index in 0..20 {
        let review = TraceReviewQuery {
            page: ObservationQuery {
                harness_id: Some(HARNESS_A.into()),
                session_id: Some("s".into()),
                before: before.clone(),
                snapshot_id: snapshot,
                limit: 2,
            },
            trace_source_id: OTLP.into(),
            trace_id: trace.clone(),
            expected_worker_id: None,
            linked_traces: true,
        };
        let v1 = fixture.v1.review_trace_turn(&review, None).unwrap();
        let v2 = review_trace_turn(&fixture.compact, &review, None).unwrap();
        assert_eq!(v2, v1, "review linked page {page_index}");
        let page = v2.expect("resolved review");
        assert_eq!(page.turn_id, "t1");
        if !page.page.has_more {
            break;
        }
        before = page.page.older_position();
        snapshot = Some(page.page.snapshot_id);
    }
    let unlinked_review = TraceReviewQuery {
        page: ObservationQuery {
            harness_id: Some(HARNESS_A.into()),
            session_id: Some("s".into()),
            before: None,
            snapshot_id: None,
            limit: 8,
        },
        trace_source_id: OTLP.into(),
        trace_id: trace.clone(),
        expected_worker_id: None,
        linked_traces: false,
    };
    let v1 = fixture
        .v1
        .review_trace_turn(&unlinked_review, None)
        .unwrap();
    let v2 = review_trace_turn(&fixture.compact, &unlinked_review, None).unwrap();
    assert_eq!(v2, v1);
    assert_eq!(v2.as_ref().unwrap().page.observations.len(), 2);
    let wrong_worker_review = TraceReviewQuery {
        expected_worker_id: Some("other-worker".into()),
        ..unlinked_review.clone()
    };
    assert_eq!(
        review_trace_turn(&fixture.compact, &wrong_worker_review, None).unwrap(),
        None
    );
    assert_eq!(
        fixture
            .v1
            .review_trace_turn(&wrong_worker_review, None)
            .unwrap(),
        None
    );
    let linked_query = ObservationQuery {
        harness_id: Some(HARNESS_A.into()),
        session_id: Some("s".into()),
        snapshot_id: None,
        before: None,
        limit: 1,
    };
    let allowed = BTreeSet::from([
        ExtensionId::parse(HARNESS_A).unwrap(),
        ExtensionId::parse(OTLP).unwrap(),
    ]);
    assert_eq!(
        query_linked_turn_traces(&fixture.compact, &linked_query, "t1", None, Some(&allowed))
            .unwrap(),
        fixture
            .v1
            .query_linked_turn_traces(&linked_query, "t1", None)
            .unwrap()
    );
    assert_eq!(
        query_linked_traces_from_sources(&fixture.compact, &linked_query, &allowed).unwrap(),
        fixture
            .v1
            .query_linked_traces_from_sources(&linked_query, &allowed)
            .unwrap()
    );

    // MCP trace pages revalidate the exact operation and paginate.
    let mut mcp_rows = trace_fixture(
        OTLP,
        &trace,
        &span_mcp_one,
        "s",
        None,
        Some("t1"),
        Some(HARNESS_A),
        40,
        TraceStatus::Ok,
        [None; 6],
        None,
        None,
    );
    if let StoredKind::TraceSpan(body) = &mut mcp_rows[0].kind {
        body.target_operation_id = Some("op1".into());
    }
    let mut mcp_rows_two = trace_fixture(
        OTLP,
        &trace,
        &span_mcp_two,
        "s",
        None,
        Some("t1"),
        Some(HARNESS_A),
        50,
        TraceStatus::Ok,
        [None; 6],
        None,
        None,
    );
    if let StoredKind::TraceSpan(body) = &mut mcp_rows_two[0].kind {
        body.target_operation_id = Some("op1".into());
    }
    fixture.commit_source(OTLP, mcp_rows);
    fixture.commit_source(OTLP, mcp_rows_two);
    let current_snapshot = fixture
        .v1
        .query_observations(&ObservationQuery::latest(1))
        .unwrap()
        .snapshot_id;
    let mut before = None;
    let mut snapshot = current_snapshot;
    let mut mcp_events = Vec::new();
    for page_index in 0..20 {
        let query = McpTraceQuery {
            source_id: ExtensionId::parse(HARNESS_A).unwrap(),
            event_id: "mcp-call".into(),
            revision: 0,
            snapshot_id: snapshot,
            limit: 1,
            before: before.clone(),
        };
        let v1 = fixture.v1.query_mcp_traces(&query, Some(&allowed)).unwrap();
        let v2 = query_mcp_traces(&fixture.compact, &query, Some(&allowed)).unwrap();
        assert_eq!(v2, v1, "mcp trace page {page_index}");
        let page = v2.expect("mcp page");
        mcp_events.extend(page.observations.iter().map(|row| row.event_id.clone()));
        if !page.has_more {
            break;
        }
        before = page.older_position();
        snapshot = page.snapshot_id;
    }
    assert_eq!(mcp_events.len(), 2);
    let wrong_revision = McpTraceQuery {
        source_id: ExtensionId::parse(HARNESS_A).unwrap(),
        event_id: "mcp-call".into(),
        revision: 1,
        snapshot_id: current_snapshot,
        limit: 1,
        before: None,
    };
    assert_eq!(
        query_mcp_traces(&fixture.compact, &wrong_revision, Some(&allowed)).unwrap(),
        None
    );
    assert_eq!(
        fixture
            .v1
            .query_mcp_traces(&wrong_revision, Some(&allowed))
            .unwrap(),
        None
    );
    assert_eq!(
        query_mcp_traces(
            &fixture.compact,
            &McpTraceQuery {
                source_id: ExtensionId::parse(HARNESS_A).unwrap(),
                event_id: "mcp-call".into(),
                revision: 0,
                snapshot_id: current_snapshot,
                limit: 1,
                before: None,
            },
            Some(&BTreeSet::from([ExtensionId::parse(OTLP).unwrap()]))
        )
        .unwrap(),
        None
    );
    let replaced = agenturm_kernel::ReadSnapshot::new(
        current_snapshot.watermark(),
        Some("11111111111111111111111111111111".parse().unwrap()),
    );
    assert!(matches!(
        query_mcp_traces(
            &fixture.compact,
            &McpTraceQuery {
                source_id: ExtensionId::parse(HARNESS_A).unwrap(),
                event_id: "mcp-call".into(),
                revision: 0,
                snapshot_id: replaced,
                limit: 1,
                before: None,
            },
            None
        ),
        Err(StoreError::SnapshotReplaced)
    ));
    assert!(matches!(
        fixture.v1.query_mcp_traces(
            &McpTraceQuery {
                source_id: ExtensionId::parse(HARNESS_A).unwrap(),
                event_id: "mcp-call".into(),
                revision: 0,
                snapshot_id: replaced,
                limit: 1,
                before: None,
            },
            None
        ),
        Err(StoreError::SnapshotReplaced)
    ));
}

#[test]
fn v2_c09_negative_adversarial() {
    let mut fixture = PairFixture::open("negative");
    let source_id = ExtensionId::parse(HARNESS_A).unwrap();
    let cursor = format!(
        "v2:1:2:3:{}:{}:{}:opaque",
        "a".repeat(64),
        "b".repeat(64),
        "c".repeat(64)
    );
    fixture.commit_source_with_cursor(
        HARNESS_A,
        cursor,
        vec![
            stored_row(
                "ok-1",
                0,
                Some("neg"),
                None,
                Some("turn-1"),
                None,
                100,
                StoredKind::Activity {
                    category: "work".into(),
                },
            ),
            stored_row(
                "user-root",
                0,
                Some("neg"),
                None,
                Some("turn-1"),
                None,
                120,
                StoredKind::Message {
                    role: "user".into(),
                },
            ),
            stored_row(
                "user-worker",
                0,
                Some("neg"),
                Some("worker-a"),
                Some("turn-1"),
                None,
                121,
                StoredKind::Message {
                    role: "user".into(),
                },
            ),
        ],
    );
    fixture.commit_source(
        HARNESS_A,
        vec![stored_row(
            "ok-2",
            0,
            Some("neg"),
            None,
            Some("turn-1"),
            None,
            130,
            StoredKind::Activity {
                category: "work".into(),
            },
        )],
    );

    let base = ObservationQuery::latest(1);
    for limit in [0, agenturm_kernel::MAX_DURABLE_SNAPSHOT_OBSERVATIONS + 1] {
        let query = ObservationQuery {
            limit,
            ..base.clone()
        };
        assert!(matches!(
            query_projected_history(
                &fixture.compact,
                &query,
                &HistoryProjection::Activity,
                None,
                None,
                None
            ),
            Err(StoreError::Invalid("observation page limit is invalid"))
        ));
        assert!(matches!(
            fixture.v1.query_projected_history(
                &query,
                &HistoryProjection::Activity,
                None,
                None,
                None
            ),
            Err(StoreError::Invalid("observation page limit is invalid"))
        ));
    }
    let invalid_queries = [
        ObservationQuery {
            harness_id: Some("bad id".into()),
            ..base.clone()
        },
        ObservationQuery {
            session_id: Some("bad\nid".into()),
            ..base.clone()
        },
        ObservationQuery {
            harness_id: Some(HARNESS_A.into()),
            session_id: Some("neg".into()),
            before: Some(agenturm_kernel::ObservationPosition {
                observed_at_unix_ns: u64::MAX,
                harness_id: HARNESS_A.into(),
                event_id: "ok-1".into(),
                revision: 0,
                snapshot_id: agenturm_kernel::ReadSnapshot::new(0, None),
            }),
            snapshot_id: None,
            limit: 1,
        },
    ];
    for query in &invalid_queries {
        assert!(
            query_projected_history(
                &fixture.compact,
                query,
                &HistoryProjection::Activity,
                None,
                None,
                None
            )
            .is_err()
        );
        assert!(
            fixture
                .v1
                .query_projected_history(query, &HistoryProjection::Activity, None, None, None)
                .is_err()
        );
    }
    let current = fixture.v1.query_observations(&base).unwrap().snapshot_id;
    assert_eq!(
        current,
        fixture.v1.query_observations(&base).unwrap().snapshot_id
    );
    let future =
        agenturm_kernel::ReadSnapshot::new(current.watermark() + 100, current.incarnation());
    let future_query = ObservationQuery {
        snapshot_id: Some(future),
        ..base.clone()
    };
    assert!(matches!(
        query_projected_history(
            &fixture.compact,
            &future_query,
            &HistoryProjection::Activity,
            None,
            None,
            None
        ),
        Err(StoreError::Invalid("query snapshot ID is from the future"))
    ));
    assert!(matches!(
        fixture.v1.query_projected_history(
            &future_query,
            &HistoryProjection::Activity,
            None,
            None,
            None
        ),
        Err(StoreError::Invalid("query snapshot ID is from the future"))
    ));
    let replaced = agenturm_kernel::ReadSnapshot::new(
        current.watermark(),
        Some("11111111111111111111111111111111".parse().unwrap()),
    );
    let replaced_query = ObservationQuery {
        snapshot_id: Some(replaced),
        ..base.clone()
    };
    for projection in [
        HistoryProjection::Activity,
        HistoryProjection::WorkLog,
        HistoryProjection::Permissions,
    ] {
        assert!(matches!(
            query_projected_history(
                &fixture.compact,
                &replaced_query,
                &projection,
                None,
                None,
                None
            ),
            Err(StoreError::SnapshotReplaced)
        ));
        assert!(matches!(
            fixture
                .v1
                .query_projected_history(&replaced_query, &projection, None, None, None),
            Err(StoreError::SnapshotReplaced)
        ));
    }
    // Exact projection validation precedes handlng invalid worker-turn scope.
    let bad_trace_projection = HistoryProjection::Traces {
        trace_id: Some("bad".into()),
    };
    assert!(matches!(
        query_projected_history(
            &fixture.compact,
            &base,
            &bad_trace_projection,
            None,
            None,
            None
        ),
        Err(StoreError::Invalid(
            "exact trace history requires a telemetry source and trace"
        ))
    ));
    assert!(matches!(
        fixture
            .v1
            .query_projected_history(&base, &bad_trace_projection, None, None, None),
        Err(StoreError::Invalid(
            "exact trace history requires a telemetry source and trace"
        ))
    ));

    // Usage validation parity.
    let bad_windows = [
        UsageHistoryQuery {
            source_id: None,
            session_id: None,
            snapshot_id: None,
            end_unix_ns: 0,
        },
        UsageHistoryQuery {
            source_id: None,
            session_id: None,
            snapshot_id: None,
            end_unix_ns: DAY_NS * 6 - 1,
        },
        UsageHistoryQuery {
            source_id: None,
            session_id: Some("neg".into()),
            snapshot_id: None,
            end_unix_ns: 10 * DAY_NS,
        },
        UsageHistoryQuery {
            source_id: Some(source_id.clone()),
            session_id: Some("bad\nid".into()),
            snapshot_id: None,
            end_unix_ns: 10 * DAY_NS,
        },
    ];
    for query in &bad_windows {
        assert!(query_usage_history(&fixture.compact, query, None).is_err());
        assert!(fixture.v1.query_usage_history(query, None).is_err());
    }
    let denied = BTreeSet::from([ExtensionId::parse(OTLP_DENIED).unwrap()]);
    let denied_usage = UsageHistoryQuery {
        source_id: Some(source_id.clone()),
        session_id: None,
        snapshot_id: Some(replaced),
        end_unix_ns: 10 * DAY_NS,
    };
    assert!(matches!(
        query_usage_history(&fixture.compact, &denied_usage, Some(&denied)),
        Err(StoreError::Invalid("usage source is unavailable"))
    ));
    assert!(matches!(
        fixture.v1.query_usage_history(&denied_usage, Some(&denied)),
        Err(StoreError::Invalid("usage source is unavailable"))
    ));
    let usage_future = UsageHistoryQuery {
        source_id: Some(source_id.clone()),
        session_id: None,
        snapshot_id: Some(future),
        end_unix_ns: 10 * DAY_NS,
    };
    assert!(matches!(
        query_usage_history(&fixture.compact, &usage_future, None),
        Err(StoreError::Invalid("query snapshot ID is from the future"))
    ));
    let usage_replaced = UsageHistoryQuery {
        snapshot_id: Some(replaced),
        ..usage_future
    };
    assert!(matches!(
        query_usage_history(&fixture.compact, &usage_replaced, None),
        Err(StoreError::SnapshotReplaced)
    ));
    assert!(matches!(
        fixture.v1.query_usage_history(&usage_replaced, None),
        Err(StoreError::SnapshotReplaced)
    ));

    // Metric validation parity.
    let metric_bad = [
        MetricHistoryQuery::Series {
            source_id: None,
            snapshot_id: None,
            after: None,
            search: None,
            limit: 0,
        },
        MetricHistoryQuery::Series {
            source_id: None,
            snapshot_id: None,
            after: None,
            search: Some(" ".into()),
            limit: 1,
        },
        MetricHistoryQuery::Series {
            source_id: Some(ExtensionId::parse(HARNESS_A).unwrap()),
            snapshot_id: None,
            after: None,
            search: None,
            limit: 1,
        },
        MetricHistoryQuery::Points {
            series: crate::metric_history::MetricSeriesKey {
                source_id: ExtensionId::parse(OTLP_METRIC).unwrap(),
                series_id: "bad".into(),
            },
            snapshot_id: current,
            before: None,
            limit: 1,
        },
        MetricHistoryQuery::Exemplar {
            point: MetricPointPosition {
                series: MetricSeriesKey {
                    source_id: ExtensionId::parse(OTLP_METRIC).unwrap(),
                    series_id: "0".repeat(64),
                },
                snapshot_id: current,
                observed_at_unix_ns: 1,
                event_id: "event".into(),
            },
            exemplar_index: 16,
        },
    ];
    for query in &metric_bad {
        assert!(query_metric_history(&fixture.compact, query, None).is_err());
        assert!(fixture.v1.query_metric_history(query, None).is_err());
    }
    let metric_series = MetricSeriesKey {
        source_id: ExtensionId::parse(OTLP_METRIC).unwrap(),
        series_id: "0".repeat(64),
    };
    let metric_denied = MetricHistoryQuery::Points {
        series: metric_series.clone(),
        snapshot_id: current,
        before: None,
        limit: 1,
    };
    assert!(matches!(
        query_metric_history(&fixture.compact, &metric_denied, Some(&denied)),
        Err(StoreError::Invalid("metric source is unavailable"))
    ));
    assert!(matches!(
        fixture
            .v1
            .query_metric_history(&metric_denied, Some(&denied)),
        Err(StoreError::Invalid("metric source is unavailable"))
    ));
    let metric_future = MetricHistoryQuery::Points {
        series: metric_series.clone(),
        snapshot_id: future,
        before: None,
        limit: 1,
    };
    assert!(matches!(
        query_metric_history(&fixture.compact, &metric_future, None),
        Err(StoreError::Invalid("query snapshot ID is from the future"))
    ));
    let metric_replaced = MetricHistoryQuery::Points {
        series: metric_series,
        snapshot_id: replaced,
        before: None,
        limit: 1,
    };
    assert!(matches!(
        query_metric_history(&fixture.compact, &metric_replaced, None),
        Err(StoreError::SnapshotReplaced)
    ));
    assert!(matches!(
        fixture.v1.query_metric_history(&metric_replaced, None),
        Err(StoreError::SnapshotReplaced)
    ));

    // Trace query validation and inaccessible source errors.
    let invalid_standalone = [
        StandaloneTraceQuery {
            source_id: ExtensionId::parse(HARNESS_A).unwrap(),
            session_id: "neg".into(),
            trace_id: "1".repeat(32),
            worker_id: None,
            snapshot_id: None,
            before: None,
            limit: 1,
        },
        StandaloneTraceQuery {
            source_id: ExtensionId::parse(OTLP).unwrap(),
            session_id: "neg".into(),
            trace_id: "bad".into(),
            worker_id: None,
            snapshot_id: None,
            before: None,
            limit: 1,
        },
        StandaloneTraceQuery {
            source_id: ExtensionId::parse(OTLP).unwrap(),
            session_id: "neg".into(),
            trace_id: "1".repeat(32),
            worker_id: None,
            snapshot_id: None,
            before: None,
            limit: 0,
        },
    ];
    for query in &invalid_standalone {
        assert!(query_standalone_trace(&fixture.compact, query, None).is_err());
        assert!(fixture.v1.query_standalone_trace(query, None).is_err());
    }
    let valid_standalone = StandaloneTraceQuery {
        source_id: ExtensionId::parse(OTLP).unwrap(),
        session_id: "neg".into(),
        trace_id: "1".repeat(32),
        worker_id: None,
        snapshot_id: None,
        before: None,
        limit: 1,
    };
    assert!(matches!(
        query_standalone_trace(&fixture.compact, &valid_standalone, Some(&denied)),
        Err(StoreError::Invalid("trace source is unavailable"))
    ));
    assert!(matches!(
        fixture
            .v1
            .query_standalone_trace(&valid_standalone, Some(&denied)),
        Err(StoreError::Invalid("trace source is unavailable"))
    ));
    let mcp_missing = McpTraceQuery {
        source_id: source_id.clone(),
        event_id: "missing-mcp".into(),
        revision: 0,
        snapshot_id: current,
        limit: 1,
        before: None,
    };
    assert_eq!(
        query_mcp_traces(&fixture.compact, &mcp_missing, None).unwrap(),
        None
    );
    assert_eq!(
        fixture.v1.query_mcp_traces(&mcp_missing, None).unwrap(),
        None
    );
    assert!(matches!(
        resolve_trace_turn(
            &fixture.compact,
            &TraceTurnQuery {
                harness_id: OTLP.into(),
                session_id: "neg".into(),
                trace_source_id: OTLP.into(),
                trace_id: "1".repeat(32),
                snapshot_id: None,
            }
        ),
        Err(StoreError::Invalid(
            "trace source, owner, or identity is invalid"
        ))
    ));

    // Content grants: epochs, binding replacement, bound/source revocation and
    // stale token rejection stay aligned with V1.
    let scope_a = ContentGrantScope::new(source_id.clone(), ContentKind::CodexUserText, [1; 32]);
    let scope_b = ContentGrantScope::new(source_id.clone(), ContentKind::CodexUserText, [2; 32]);
    let scope_c = ContentGrantScope::new(source_id.clone(), ContentKind::PiUserText, [1; 32]);
    let v1_a = fixture.v1.grant_content(&scope_a).unwrap();
    let v2_a = grant_content(&fixture.compact, &scope_a).unwrap();
    assert_eq!(v1_a.epoch(), v2_a.epoch());
    assert_eq!(fixture.v1.grant_content(&scope_a).unwrap().epoch(), 1);
    assert_eq!(
        grant_content(&fixture.compact, &scope_a).unwrap().epoch(),
        1
    );
    assert_eq!(
        current_content_grant(&fixture.compact, &scope_a)
            .unwrap()
            .map(|grant| grant.epoch()),
        Some(1)
    );
    assert_eq!(
        fixture
            .v1
            .current_content_grant(&scope_a)
            .unwrap()
            .map(|grant| grant.epoch()),
        Some(1)
    );
    let v1_b = fixture.v1.grant_content(&scope_b).unwrap();
    let v2_b = grant_content(&fixture.compact, &scope_b).unwrap();
    assert_eq!(v1_b.epoch(), v2_b.epoch());
    assert_eq!(v2_b.epoch(), 2);
    assert_eq!(fixture.v1.current_content_grant(&scope_a).unwrap(), None);
    assert_eq!(
        current_content_grant(&fixture.compact, &scope_a)
            .unwrap()
            .map(|g| g.epoch()),
        None
    );
    assert!(matches!(
        fixture.v1.verify_content_grant(&scope_a, &v1_a),
        Err(StoreError::StaleContentGrant)
    ));
    assert!(matches!(
        verify_content_grant(&fixture.compact, &scope_a, &v2_a),
        Err(StoreError::StaleContentGrant)
    ));
    fixture.v1.verify_content_grant(&scope_b, &v1_b).unwrap();
    verify_content_grant(&fixture.compact, &scope_b, &v2_b).unwrap();
    assert!(!fixture.v1.revoke_bound_content(&scope_a).unwrap());
    assert!(!revoke_bound_content(&fixture.compact, &scope_a).unwrap());
    assert!(fixture.v1.revoke_bound_content(&scope_b).unwrap());
    assert!(revoke_bound_content(&fixture.compact, &scope_b).unwrap());
    assert_eq!(fixture.v1.current_content_grant(&scope_b).unwrap(), None);
    assert_eq!(
        current_content_grant(&fixture.compact, &scope_b)
            .unwrap()
            .map(|g| g.epoch()),
        None
    );
    assert!(matches!(
        verify_content_grant(&fixture.compact, &scope_b, &v2_b),
        Err(StoreError::StaleContentGrant)
    ));
    assert!(
        !fixture
            .v1
            .revoke_content(&source_id, ContentKind::CodexUserText)
            .unwrap()
    );
    assert!(!revoke_content(&fixture.compact, &source_id, ContentKind::CodexUserText).unwrap());
    let _ = fixture.v1.grant_content(&scope_c).unwrap();
    let _ = grant_content(&fixture.compact, &scope_c).unwrap();
    assert!(fixture.v1.revoke_source_content(&source_id).unwrap());
    assert!(revoke_source_content(&fixture.compact, &source_id).unwrap());
    assert!(!fixture.v1.revoke_source_content(&source_id).unwrap());
    assert!(!revoke_source_content(&fixture.compact, &source_id).unwrap());

    // Grant-free prompt reference evidence parity (worker vs root scope).
    let user_scope = ContentGrantScope::new(source_id.clone(), ContentKind::CodexUserText, [7; 32]);
    for worker in [None, Some("worker-a")] {
        let v1_refs = fixture
            .v1
            .current_user_text_references(&user_scope, "neg", worker)
            .unwrap();
        let v2_refs =
            current_user_text_references(&fixture.compact, &user_scope, "neg", worker).unwrap();
        assert_eq!(v2_refs, v1_refs);
    }
    let v1_evidence = fixture
        .v1
        .current_user_text_evidence(&user_scope, "user-root", 0, None)
        .unwrap();
    let v2_evidence =
        current_user_text_evidence(&fixture.compact, &user_scope, "user-root", 0, None).unwrap();
    assert!(v1_evidence.is_some());
    assert_eq!(v2_evidence, v1_evidence);
    let wrong_kind_scope =
        ContentGrantScope::new(source_id.clone(), ContentKind::PiEditDetail, [7; 32]);
    assert!(matches!(
        fixture
            .v1
            .current_user_text_references(&wrong_kind_scope, "neg", None),
        Err(StoreError::StaleContentGrant)
    ));
    assert!(matches!(
        current_user_text_references(&fixture.compact, &wrong_kind_scope, "neg", None),
        Err(StoreError::StaleContentGrant)
    ));

    // Malformed, oversized and code-mismatched compact payloads fail closed.
    let compact_source_key: i64 = fixture
        .compact
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id=?1",
            params![HARNESS_A.as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    // The V1 schema's expression indexes reject a malformed in-place payload;
    // the compact reader still fails closed if a row is corrupted directly.
    assert!(
        fixture
            .v1
            .connection
            .execute(
                "UPDATE agenturm_observations SET kind_json='{bad' WHERE source_id=?1 AND event_id='ok-2' AND revision=0",
                params![HARNESS_A],
            )
            .is_err()
    );
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET kind_json='{bad' WHERE source_key=?1 AND event_id='ok-2' AND revision=0",
            params![compact_source_key],
        )
        .unwrap();
    let neg_query = ObservationQuery {
        harness_id: Some(HARNESS_A.into()),
        session_id: Some("neg".into()),
        snapshot_id: None,
        before: None,
        limit: 64,
    };
    assert!(
        query_projected_history(
            &fixture.compact,
            &neg_query,
            &HistoryProjection::WorkLog,
            None,
            None,
            None
        )
        .is_err()
    );
    // Oversized valid JSON is rejected before decoding.
    let oversized = format!(
        r#"{{"kind":"activity","category":"{}"}}"#,
        "x".repeat(super::MAX_KIND_JSON_BYTES + 16)
    );
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET kind_json=?1 WHERE source_key=?2 AND event_id='ok-2' AND revision=0",
            params![oversized, compact_source_key],
        )
        .unwrap();
    assert!(matches!(
        query_projected_history(
            &fixture.compact,
            &neg_query,
            &HistoryProjection::WorkLog,
            None,
            None,
            None
        ),
        Err(StoreError::Invalid(
            "stored observation kind exceeds byte limit"
        ))
    ));
    // Stable code / payload mismatch fails closed.
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET kind_json='{\"kind\":\"activity\",\"category\":\"work\"}', kind_code=999 WHERE source_key=?1 AND event_id='ok-2' AND revision=0",
            params![compact_source_key],
        )
        .unwrap();
    assert!(
        query_projected_history(
            &fixture.compact,
            &neg_query,
            &HistoryProjection::WorkLog,
            None,
            None,
            None
        )
        .is_err()
    );
}

#[test]
fn v2_c09_trace_graph_dedup() {
    let mut fixture = PairFixture::open("trace-graph-dedup");
    let end = 10 * DAY_NS + 100;
    let at = 10 * DAY_NS + 3;
    let trace = "b".repeat(32);
    let root_id = "1".repeat(16);
    let child_id = "2".repeat(16);
    let leaf_id = "3".repeat(16);
    for (span_id, parent, tokens) in [
        (
            &root_id,
            None,
            [Some(100), Some(50), None, None, None, None],
        ),
        (
            &child_id,
            Some(&root_id),
            [Some(40), Some(10), None, None, None, None],
        ),
        (
            &leaf_id,
            Some(&child_id),
            [Some(7), None, None, None, None, None],
        ),
    ] {
        let mut rows = trace_fixture(
            OTLP,
            &trace,
            span_id,
            "dedup-session",
            None,
            None,
            None,
            at,
            TraceStatus::Ok,
            tokens,
            None,
            Some((false, false)),
        );
        if let StoredKind::TraceSpan(span) = &mut rows[0].kind {
            span.parent_span_id = parent.cloned();
        }
        fixture.commit_source(OTLP, rows);
    }
    // A parent classified as an agent run contributes no duplicate counters.
    let run_trace = "c".repeat(32);
    let run_span = "4".repeat(16);
    fixture.commit_source(
        OTLP,
        trace_fixture(
            OTLP,
            &run_trace,
            &run_span,
            "dedup-session",
            None,
            None,
            None,
            at,
            TraceStatus::Ok,
            [Some(1000), None, None, None, None, None],
            None,
            Some((true, false)),
        ),
    );
    let query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: None,
        end_unix_ns: end,
    };
    let v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let v2 = query_usage_history(&fixture.compact, &query, None).unwrap();
    assert_eq!(v2, v1);
    let day = &v2.days[6];
    assert_eq!(day.span.input_tokens.as_deref(), Some("1147"));
    assert_eq!(day.traces.traces, 2);
    assert_eq!(day.traces.tokens.reports, 2);
    assert_eq!(day.traces.tokens.input_tokens.as_deref(), Some("7"));
    assert_eq!(day.traces.tokens.output_tokens.as_deref(), Some("10"));
    assert_eq!(day.traces.tokens.total_tokens, None);
    assert_eq!(day.traces.partial_traces, 0);
    assert_eq!(day.traces.traces_missing_exact_cost, 2);
    assert_eq!(day.traces.costs.len(), 0);
    assert_eq!(day.combined.tokens.input_tokens.as_deref(), Some("7"));
    assert_eq!(day.combined.tokens.output_tokens.as_deref(), Some("10"));
    assert_eq!(day.combined.tokens.total_tokens, None);
}

#[test]
fn v2_c09_usage_scan_coverage() {
    let mut fixture = PairFixture::open("usage-scan-coverage");
    let day = 10 * DAY_NS;
    let end = day + 10_000_000_000;
    let total = 16_385usize;
    let base_at = day + 1_000;
    let mut remaining = total;
    let mut index = 0usize;
    while remaining > 0 {
        let count = remaining.min(2_048);
        let rows = (0..count)
            .map(|offset| {
                let i = index + offset;
                stored_row(
                    &format!("scan-{i:05}"),
                    0,
                    Some("scan-session"),
                    None,
                    None,
                    None,
                    base_at + (i as u64) * 1_000,
                    usage_kind(Some((i % 10) as u64 + 1), None, None),
                )
            })
            .collect();
        fixture.commit_source(HARNESS_A, rows);
        index += count;
        remaining -= count;
    }
    let query = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse(HARNESS_A).unwrap()),
        session_id: Some("scan-session".into()),
        snapshot_id: None,
        end_unix_ns: end,
    };
    let v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let mut work = super::v2_projection_usage::UsageProjectionWork::default();
    let v2 = super::v2_projection_usage::query_usage_history_with_work(
        &fixture.compact,
        &query,
        None,
        &mut work,
    )
    .unwrap();
    assert_eq!(v2, v1);
    assert!(v2.scan_limited);
    assert_eq!(v2.days[6].native.reports, 16_384);
    assert!(v2.days[6].scan_partial);
    assert!(v2.days.iter().all(|day| day.scan_partial));
    assert_eq!(v2.retention_cutoff_unix_ns, v1.retention_cutoff_unix_ns);
    assert_eq!(work.raw_usage_candidates, 16_385);
    assert_eq!(
        work.activity_log_candidates, 0,
        "non-OTLP source facts do not enter the activity-log scan"
    );
    assert!(work.sqlite_vm_steps > 0);
    assert!(
        work.sqlite_vm_steps < 5_000_000,
        "usage projection used {} SQLite VM steps (raw {}, structural {}, trace {}, logs {})",
        work.sqlite_vm_steps,
        work.raw_usage_vm_steps,
        work.structural_vm_steps,
        work.trace_member_vm_steps,
        work.activity_log_vm_steps
    );
}

#[test]
fn v2_c09_unrelated_tool_rows_do_not_consume_activity_log_scan_budget() {
    let mut fixture = PairFixture::open("tool-heavy-log-scan");
    let total = 32_768usize;
    let mut next = 0usize;
    while next < total {
        let count = (total - next).min(2_048);
        let rows = (next..next + count)
            .map(|index| {
                stored_row(
                    &format!("tool-heavy-{index:05}"),
                    0,
                    Some("tool-heavy-session"),
                    None,
                    None,
                    None,
                    10 * DAY_NS + index as u64 + 1,
                    StoredKind::Tool {
                        category: "shell".into(),
                        result: "succeeded".into(),
                        operation: None,
                    },
                )
            })
            .collect();
        fixture.commit_source(HARNESS_A, rows);
        next += count;
    }

    let query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: None,
        end_unix_ns: 11 * DAY_NS,
    };
    let v1 = fixture.v1.query_usage_history(&query, None).unwrap();
    let mut work = super::v2_projection_usage::UsageProjectionWork::default();
    let compact = super::v2_projection_usage::query_usage_history_with_work(
        &fixture.compact,
        &query,
        None,
        &mut work,
    )
    .unwrap();

    assert_eq!(compact, v1, "unrelated tool rows preserve C09 parity");
    assert!(!compact.scan_limited);
    assert!(
        compact
            .days
            .iter()
            .all(|day| day.native.reports == 0 && !day.scan_partial)
    );
    assert_eq!(work.raw_usage_candidates, 0);
    assert_eq!(work.structural_candidates, 0);
    assert_eq!(work.activity_log_candidates, 0);
    assert_eq!(work.activity_log_rows_examined, 0);
    assert_eq!(work.activity_log_vm_steps, 0);
    assert!(
        work.source_rows_read <= 3,
        "bounded source discovery read {} source rows",
        work.source_rows_read
    );
    assert!(
        work.sqlite_vm_steps < 500_000,
        "irrelevant tool rows caused {} SQLite VM steps",
        work.sqlite_vm_steps
    );
}

#[test]
fn v2_c09_incomplete_source_discovery_still_scans_for_activity_logs() {
    let mut fixture = PairFixture::open("log-source-discovery");
    let day = 10 * DAY_NS;
    for index in 0..257 {
        fixture.commit_source(
            &format!("zzz.decoy-{index:03}"),
            vec![stored_row(
                "decoy",
                0,
                Some("decoy-session"),
                None,
                None,
                None,
                day + index + 1,
                StoredKind::Activity {
                    category: "work".into(),
                },
            )],
        );
    }
    fixture.commit_source(
        OTLP,
        vec![stored_row(
            &format!("otlp-log:{:064x}", 1),
            0,
            Some("log-session"),
            None,
            None,
            None,
            day + 500,
            StoredKind::OtlpActivityLog(OtlpActivityLog {
                reported_error: true,
                target_source_id: None,
                usage: None,
                cost: None,
            }),
        )],
    );
    let query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: None,
        end_unix_ns: day + 1_000,
    };
    let mut work = super::v2_projection_usage::UsageProjectionWork::default();
    let compact = super::v2_projection_usage::query_usage_history_with_work(
        &fixture.compact,
        &query,
        None,
        &mut work,
    )
    .unwrap();
    assert!(compact.scan_limited);
    assert_eq!(compact.days[6].logs.as_ref().expect("visible log").logs, 1);
    assert!(work.activity_log_candidates > 0);
    assert!(work.activity_log_candidates <= 258);
    assert_eq!(work.activity_log_rows_examined, 1);

    let allowed_sources = BTreeSet::from([ExtensionId::parse("zzz.decoy-000").unwrap()]);
    let restricted = query_usage_history(&fixture.compact, &query, Some(&allowed_sources)).unwrap();
    assert!(restricted.days.iter().all(|day| day.logs.is_none()));
}
