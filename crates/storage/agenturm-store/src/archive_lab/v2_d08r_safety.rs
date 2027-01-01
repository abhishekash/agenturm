//! D08R safety proofs bound to the D14 candidate schema (1403).
//!
//! Test-only code: candidate-bound A03 parity, A04 fault/recovery races,
//! D07 access/mixed/corruption, grant revocation, backup/restore, strict
//! runtime pager evidence and decode-memory evidence. No production schema,
//! migration, wiring, or V5 promotion is introduced.

use super::v2_d14_parity::{
    CandidateFilter, Scratch, WorkTotals, assert_pages_equal, collect_candidate,
    collect_candidate_filtered, collect_v1,
};
use super::*;
use crate::archive_lab::{self, D10Error};
use crate::archive_lab_ranges::{D11Error, RangeHistoryResult};
use crate::evidence_codec::{
    DECOMPRESS_STACK_SCRATCH_BYTES, MAX_BLOCK_COMPRESSED_BYTES, MAX_BLOCK_RECORDS,
    MAX_BLOCK_UNCOMPRESSED_BYTES,
};
use crate::v2_d08r_alloc as alloc;
use crate::v2_d08r_pcache as pcache;
use crate::v2_d14_candidate::{
    CandidateError, CandidateStore, MAX_TELEMETRY_PAYLOAD_UNCOMPRESSED_BYTES,
    decode_telemetry_payload_frame, encode_telemetry_payload_frame, query_candidate,
    telemetry_frame_digest, telemetry_payload_digest,
};
use crate::{TelemetryBinding, TelemetryPayload, TelemetryPayloadRecord};
use agenturm_kernel::{
    Observation, ObservationKind as KernelObservationKind, TraceSpan, TraceStatus,
};
use agenturm_sqlite_metrics::PagerPageScope;
use rusqlite::types::Value;
use std::collections::BTreeSet;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::Barrier;
use std::time::Instant;

const D08R_SOURCE_A: &str = SOURCE_IDS[0];
const D08R_SOURCE_B: &str = SOURCE_IDS[1];
const FAULT_CHILD_FILTER: &str = "v2_d08r_fault_child_action";
const FAULT_ACTION_ENV: &str = "AGENTURM_V2_D08R_FAULT_ACTION";
const FAULT_DB_ENV: &str = "AGENTURM_V2_D08R_FAULT_DB";
const PAGER_CHILD_ENV: &str = "AGENTURM_V2_D08R_PAGER_CHILD";
const PAGER_CHILD_FILTER: &str = "v2_d08r_strict_pager_child_probe";
const PAGER_EVIDENCE_MARKER: &str = "D08R_PAGER_RUNTIME_VERDICT ";
const MEMORY_CHILD_ENV: &str = "AGENTURM_V2_D08R_MEMORY_CHILD";
const MEMORY_CHILD_FILTER: &str = "v2_d08r_decode_memory_child_probe";
const MEMORY_CHILD_MARKER: &str = "D08R_MEMORY_CHILD_PEAK ";
const MEMORY_EVIDENCE_MARKER: &str = "D08R_DECODE_MEMORY_VERDICT ";
const DECODE_SESSION: &str = "session-decode";
const DECODE_MEMORY_REPEAT_READS: usize = 16;
const DECODE_MEMORY_CONCURRENT_READERS: usize = 4;
const DECODE_IDENTIFIER_FIELD_MAX_BYTES: usize = 512;
const DECODE_MIN_IDENTITY_FIELD_BYTES: usize = 2;
const DECODE_EVENT_ID_MAX_BYTES: usize = 256;
const DECODE_PREDECODE_REJECTION_MAX_BYTES: u64 = 128 * 1024;
const OWNER_DECODE_MEMORY_DECISION: &str = "2026-12-23";
// D10 compact header is 88 fixed bytes plus at most 1024 variable bytes.
const D10_MAX_HEADER_BYTES: usize = 88 + 1024;
const D10_MAX_FRAME_BYTES: usize = D10_MAX_HEADER_BYTES + MAX_BLOCK_COMPRESSED_BYTES;
const D10_METADATA_VERSION_OFFSET: usize = 12;
const D10_RECORD_COUNT_OFFSET: usize = 14;
const D10_UNCOMPRESSED_LEN_OFFSET: usize = 16;
const D10_COMPRESSED_LEN_OFFSET: usize = 20;
const D10_METADATA_VERSION: u16 = 1;

fn usage_row(
    event_id: &str,
    revision: u32,
    session: &str,
    worker: Option<&str>,
    observed_at_unix_ns: u64,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session.to_owned()),
            worker_id: worker.map(str::to_owned),
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns,
        kind: ObservationKind::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: None,
        },
    }
}

fn tool_row(
    event_id: &str,
    revision: u32,
    session: &str,
    observed_at_unix_ns: u64,
    result: &str,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session.to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns,
        kind: ObservationKind::Tool {
            category: "other".into(),
            result: result.to_owned(),
            operation: None,
        },
    }
}

fn make_batch(
    source: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    rows: Vec<StoredObservation>,
) -> ObservationBatch {
    ObservationBatch::new_deterministic(
        source,
        expected_cursor.map(str::to_owned),
        next_cursor.to_owned(),
        rows,
    )
    .expect("construct deterministic candidate batch")
}

fn persist_usage_grant(
    archive: &mut CandidateStore,
    source: &str,
    label: &str,
    sessions: &[&str],
) -> Result<CandidateGrant, String> {
    let scope = MetadataGrantScope::new(
        ExtensionId::parse(source).map_err(|e| format!("{source}: {e}"))?,
        MetadataGrantKind::Usage,
        fingerprint(label),
    );
    let handle = archive.persist_metadata_grant(&scope, 1, candidate_grant_nonce(label))?;
    Ok(CandidateGrant {
        handle,
        sessions: sessions
            .iter()
            .map(|session| Some((*session).to_owned()))
            .collect(),
    })
}

fn persist_tool_grant(
    archive: &mut CandidateStore,
    source: &str,
    label: &str,
    sessions: &[&str],
) -> Result<CandidateGrant, String> {
    let scope = ContentGrantScope::new(
        ExtensionId::parse(source).map_err(|e| format!("{source}: {e}"))?,
        ContentKind::PiMcpDetail,
        fingerprint(label),
    );
    let handle = archive.persist_content_grant(&scope, 1, candidate_grant_nonce(label))?;
    Ok(CandidateGrant {
        handle,
        sessions: sessions
            .iter()
            .map(|session| Some((*session).to_owned()))
            .collect(),
    })
}

fn admit_committed(archive: &mut CandidateStore, batch: &ObservationBatch) -> Result<(), String> {
    match archive.admit_batch(batch)? {
        AdmissionOutcome::Committed { inserted, .. } => {
            assert_eq!(inserted, batch.observations.len());
            Ok(())
        }
        AdmissionOutcome::Replay { .. } => Err("unexpected candidate replay".into()),
    }
}

fn candidate_source_key(archive: &CandidateStore, source: &str) -> Result<i64, String> {
    archive
        .diagnostic_connection()
        .query_row(
            "SELECT source_key FROM d10_sources WHERE source_id = ?1",
            [source],
            |row| row.get(0),
        )
        .map_err(|e| format!("candidate source key {source}: {e}"))
}

fn candidate_counts(archive: &CandidateStore) -> Result<(i64, i64, i64, i64, i64), String> {
    let connection = archive.diagnostic_connection();
    let admitted: i64 = connection
        .query_row("SELECT COUNT(*) FROM d14_admitted_batches", [], |row| {
            row.get(0)
        })
        .map_err(|e| format!("admitted count: {e}"))?;
    let hot: i64 = connection
        .query_row("SELECT COUNT(*) FROM d14_hot_rows", [], |row| row.get(0))
        .map_err(|e| format!("hot count: {e}"))?;
    let payloads: i64 = connection
        .query_row("SELECT COUNT(*) FROM d14_payloads", [], |row| row.get(0))
        .map_err(|e| format!("payload count: {e}"))?;
    let blocks: i64 = connection
        .query_row("SELECT COUNT(*) FROM d10_compact_blocks", [], |row| {
            row.get(0)
        })
        .map_err(|e| format!("block count: {e}"))?;
    let directory: i64 = connection
        .query_row("SELECT COUNT(*) FROM d14_directory", [], |row| row.get(0))
        .map_err(|e| format!("directory count: {e}"))?;
    Ok((admitted, hot, payloads, blocks, directory))
}

fn table_fingerprint(connection: &Connection) -> Result<Vec<String>, String> {
    let tables: Vec<String> = {
        let mut statement = connection
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .map_err(|e| format!("prepare table list: {e}"))?;
        statement
            .query_map([], |row| row.get(0))
            .map_err(|e| format!("query table list: {e}"))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| format!("collect table list: {e}"))?
    };
    let mut lines = Vec::new();
    for table in tables {
        lines.push(format!("--table {table}--"));
        let sql = format!("SELECT * FROM \"{table}\"");
        let mut statement = connection
            .prepare(&sql)
            .map_err(|e| format!("prepare table {table}: {e}"))?;
        let columns = statement.column_count();
        let mut rows = statement
            .query([])
            .map_err(|e| format!("query table {table}: {e}"))?;
        let mut table_lines = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|e| format!("read table {table}: {e}"))?
        {
            let mut line = String::new();
            for index in 0..columns {
                let value: Value = row.get(index).map_err(|e| format!("column {index}: {e}"))?;
                line.push_str(&format!("{value:?}|"));
            }
            table_lines.push(line);
        }
        table_lines.sort();
        lines.extend(table_lines);
    }
    Ok(lines)
}

fn candidate_state(archive: &CandidateStore) -> Result<Vec<String>, String> {
    table_fingerprint(archive.diagnostic_connection())
}

fn candidate_backup_preflight(archive_path: &Path, dest: &Path) -> Result<(), String> {
    let archive = CandidateStore::open_existing(archive_path)?;
    archive.check_integrity()?;
    checkpoint_truncate(archive.diagnostic_connection(), "D08R backup")?;
    drop(archive);
    d08::copy_sqlite_family(archive_path, dest);
    d08::assert_quiescent_sqlite_copy(dest);
    let restored = CandidateStore::open_existing(dest)?;
    restored.check_integrity()?;
    Ok(())
}

fn query_candidate_rows(
    archive: &CandidateStore,
    source: &str,
    session: Option<&str>,
    owners: &[EvidenceOwner],
    latest_revision_only: bool,
    limit: usize,
) -> Result<(Vec<Observation>, WorkTotals), String> {
    collect_candidate(
        archive,
        source,
        session,
        owners,
        latest_revision_only,
        limit,
    )
}

fn run_query_against(
    archive: &CandidateStore,
    source: &str,
    session: Option<&str>,
    owners: &[EvidenceOwner],
) -> Result<Vec<Observation>, String> {
    let snapshot = archive.snapshot().map_err(|e| e.to_string())?;
    let query = RangeHistoryQuery {
        limit: 64,
        snapshot_id: Some(snapshot.snapshot_id),
        source_id: Some(source),
        session_id: session,
        turn_id: None,
        worker_filter: None,
        before: None,
        authorized_owners: owners,
        latest_revision_only: false,
        budgets: RangeReadBudgets::sparse(),
    };
    let result = archive
        .query_candidate_in(&query, snapshot, |_| true)
        .map_err(|e| format!("{e:?}"))?;
    Ok(result.page.observations)
}

// ---------------------------------------------------------------------------
// A03 candidate-bound parity
// ---------------------------------------------------------------------------

#[test]
fn v2_d08r_a03_candidate_unknown_incomplete_usage_and_batch_boundary_parity() {
    let scratch = Scratch::new("d08r-a03-unknown");
    let left_db = scratch.root.join("left.sqlite");
    let right_db = scratch.root.join("right.sqlite");
    let mut left = CandidateStore::create_fresh(&left_db).expect("create left candidate");
    let mut right = CandidateStore::create_fresh(&right_db).expect("create right candidate");
    let left_grant = persist_usage_grant(
        &mut left,
        D08R_SOURCE_A,
        "d08r:a03:left",
        &["session-unknown"],
    )
    .expect("left grant");
    let right_grant = persist_usage_grant(
        &mut right,
        D08R_SOURCE_A,
        "d08r:a03:right",
        &["session-unknown"],
    )
    .expect("right grant");

    let left_batch = make_batch(
        D08R_SOURCE_A,
        None,
        "unknown-left",
        vec![usage_row(
            "fixture-event-usage-unknown",
            0,
            "session-unknown",
            None,
            BASE_TIME_NS + 1_000,
            None,
            Some(5),
        )],
    );
    let right_batch = make_batch(
        D08R_SOURCE_A,
        None,
        "unknown-right",
        vec![usage_row(
            "fixture-event-usage-unknown",
            0,
            "session-unknown",
            None,
            BASE_TIME_NS + 1_000,
            Some(0),
            Some(5),
        )],
    );
    admit_committed(&mut left, &left_batch).expect("left admit");
    admit_committed(&mut right, &right_batch).expect("right admit");

    let left_owner = left_grant
        .owner(&left, Some("session-unknown".into()))
        .expect("left owner");
    let right_owner = right_grant
        .owner(&right, Some("session-unknown".into()))
        .expect("right owner");
    let (left_rows, _) = query_candidate_rows(
        &left,
        D08R_SOURCE_A,
        Some("session-unknown"),
        &[left_owner],
        false,
        16,
    )
    .expect("left candidate query");
    let (right_rows, _) = query_candidate_rows(
        &right,
        D08R_SOURCE_A,
        Some("session-unknown"),
        &[right_owner],
        false,
        16,
    )
    .expect("right candidate query");
    assert_eq!(left_rows.len(), 1);
    assert_eq!(right_rows.len(), 1);
    assert_ne!(
        left_rows[0], right_rows[0],
        "unknown usage must not compare equal to explicit zero"
    );
    match &left_rows[0].kind {
        KernelObservationKind::Usage {
            input_tokens,
            output_tokens,
            total_tokens,
            ..
        } => {
            assert_eq!(input_tokens, &None);
            assert_eq!(output_tokens, &Some(5));
            assert_eq!(total_tokens, &None);
        }
        other => panic!("unexpected left kind {other:?}"),
    }
    match &right_rows[0].kind {
        KernelObservationKind::Usage {
            input_tokens,
            output_tokens,
            total_tokens,
            ..
        } => {
            assert_eq!(input_tokens, &Some(0));
            assert_eq!(output_tokens, &Some(5));
            assert_eq!(total_tokens, &None);
        }
        other => panic!("unexpected right kind {other:?}"),
    }
    left.check_integrity().expect("left integrity");
    right.check_integrity().expect("right integrity");

    // Same observations admitted under fine versus coarse batch boundaries
    // must match each other and the V1 baseline.
    let v1_path = scratch.root.join("v1.sqlite");
    let mut v1 = Store::open_fresh_with_page_size(&v1_path, 4096).expect("open V1 baseline");
    let fine_db = scratch.root.join("fine.sqlite");
    let coarse_db = scratch.root.join("coarse.sqlite");
    let mut fine = CandidateStore::create_fresh(&fine_db).expect("create fine candidate");
    let mut coarse = CandidateStore::create_fresh(&coarse_db).expect("create coarse candidate");
    let fine_grant = persist_usage_grant(
        &mut fine,
        D08R_SOURCE_A,
        "d08r:a03:fine",
        &["session-1", "session-2"],
    )
    .expect("fine grant");
    let coarse_grant = persist_usage_grant(
        &mut coarse,
        D08R_SOURCE_A,
        "d08r:a03:coarse",
        &["session-1", "session-2"],
    )
    .expect("coarse grant");

    let row_a = usage_row(
        "batch-a",
        0,
        "session-1",
        None,
        BASE_TIME_NS + 10,
        Some(1),
        Some(2),
    );
    let row_b = usage_row(
        "batch-b",
        0,
        "session-1",
        None,
        BASE_TIME_NS + 20,
        Some(3),
        Some(4),
    );
    let row_c = usage_row(
        "batch-c",
        0,
        "session-2",
        None,
        BASE_TIME_NS + 30,
        Some(5),
        Some(6),
    );
    let row_d = usage_row(
        "batch-d",
        1,
        "session-2",
        None,
        BASE_TIME_NS + 40,
        Some(0),
        Some(7),
    );
    let fine_batches = vec![
        make_batch(D08R_SOURCE_A, None, "1", vec![row_a.clone()]),
        make_batch(
            D08R_SOURCE_A,
            Some("1"),
            "2",
            vec![row_b.clone(), row_c.clone(), row_d.clone()],
        ),
    ];
    let coarse_batch = make_batch(
        D08R_SOURCE_A,
        None,
        "coarse-1",
        vec![row_a.clone(), row_b.clone(), row_c.clone(), row_d.clone()],
    );
    for batch in &fine_batches {
        admit_committed(&mut fine, batch).expect("fine candidate admit");
        v1.commit_batch(batch).expect("V1 baseline admit");
    }
    admit_committed(&mut coarse, &coarse_batch).expect("coarse candidate admit");
    assert_eq!(
        fine.fixture_cursor(D08R_SOURCE_A).expect("fine cursor"),
        Some("2".to_owned())
    );
    assert_eq!(
        coarse.fixture_cursor(D08R_SOURCE_A).expect("coarse cursor"),
        Some("coarse-1".to_owned())
    );
    let fine_owners = vec![
        fine_grant
            .owner(&fine, Some("session-1".into()))
            .expect("fine owner 1"),
        fine_grant
            .owner(&fine, Some("session-2".into()))
            .expect("fine owner 2"),
    ];
    let coarse_owners = vec![
        coarse_grant
            .owner(&coarse, Some("session-1".into()))
            .expect("coarse owner 1"),
        coarse_grant
            .owner(&coarse, Some("session-2".into()))
            .expect("coarse owner 2"),
    ];
    let (fine_rows, _) = query_candidate_rows(&fine, D08R_SOURCE_A, None, &fine_owners, false, 64)
        .expect("fine query");
    let (coarse_rows, _) =
        query_candidate_rows(&coarse, D08R_SOURCE_A, None, &coarse_owners, false, 64)
            .expect("coarse query");
    let v1_rows = collect_v1(&v1, D08R_SOURCE_A, None, 2).expect("V1 query");
    assert_eq!(fine_rows.len(), 4);
    assert_pages_equal(
        "fine candidate vs V1 split boundaries",
        &v1_rows,
        &fine_rows,
    )
    .expect("fine vs V1 parity");
    assert_pages_equal(
        "fine vs coarse candidate batch boundaries",
        &fine_rows,
        &coarse_rows,
    )
    .expect("fine vs coarse parity");
    fine.check_integrity().expect("fine integrity");
    coarse.check_integrity().expect("coarse integrity");
}

#[test]
fn v2_d08r_a03_candidate_scope_workerless_and_missing_rows_never_leak() {
    let scratch = Scratch::new("d08r-a03-scope");
    let db = scratch.root.join("scope.sqlite");
    let mut archive = CandidateStore::create_fresh(&db).expect("create scope candidate");
    let grant_a = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_A,
        "d08r:a03:scope",
        &["session-a"],
    )
    .expect("scope grant A");
    let grant_b = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_B,
        "d08r:a03:scope-b",
        &["session-b"],
    )
    .expect("scope grant B");
    let batch_a = make_batch(
        D08R_SOURCE_A,
        None,
        "scope-a-1",
        vec![usage_row(
            "scope-event-a",
            0,
            "session-a",
            None,
            BASE_TIME_NS + 100,
            Some(1),
            None,
        )],
    );
    let batch_b = make_batch(
        D08R_SOURCE_B,
        None,
        "scope-b-1",
        vec![usage_row(
            "scope-event-b",
            0,
            "session-b",
            Some("worker-b"),
            BASE_TIME_NS + 200,
            Some(2),
            None,
        )],
    );
    admit_committed(&mut archive, &batch_a).expect("admit A");
    admit_committed(&mut archive, &batch_b).expect("admit B");

    let owner_a = grant_a
        .owner(&archive, Some("session-a".into()))
        .expect("owner A");
    let owner_b = grant_b
        .owner(&archive, Some("session-b".into()))
        .expect("owner B");

    // Wrong-source authorization owner cannot see source A rows or produce an
    // authorization error path that leaks data.
    let cross = query_candidate_rows(
        &archive,
        D08R_SOURCE_A,
        None,
        std::slice::from_ref(&owner_b),
        false,
        64,
    )
    .expect("cross-source query returns empty");
    assert!(
        cross.0.is_empty(),
        "source B owner must not see source A rows"
    );

    // Session-specific query for an owner in another session returns empty.
    let wrong_session = query_candidate_rows(
        &archive,
        D08R_SOURCE_A,
        Some("session-other"),
        std::slice::from_ref(&owner_a),
        false,
        64,
    )
    .expect("wrong-session query returns empty");
    assert!(wrong_session.0.is_empty());

    // Fabricated access domain is denied, not silently treated as authorized.
    let fabricated = EvidenceOwner::new(
        D08R_SOURCE_A,
        Some("session-a".into()),
        "synthetic-missing-access-domain",
    )
    .expect("construct synthetic denied owner");
    let denied = query_candidate_rows(
        &archive,
        D08R_SOURCE_A,
        Some("session-a"),
        &[fabricated],
        false,
        64,
    )
    .expect_err("fabricated owner must be denied");
    assert!(
        denied.contains("no persisted grant") || denied.contains("authorization denied"),
        "unexpected fabricated-owner error: {denied}"
    );

    // Workerless result is visible without a worker filter and hidden by a
    // worker filter demanding a worker identity.
    let worker_less = query_candidate_rows(
        &archive,
        D08R_SOURCE_A,
        Some("session-a"),
        std::slice::from_ref(&owner_a),
        false,
        64,
    )
    .expect("workerless query");
    assert_eq!(worker_less.0.len(), 1);
    let filtered = collect_candidate_filtered(
        &archive,
        D08R_SOURCE_A,
        std::slice::from_ref(&owner_a),
        CandidateFilter {
            session: Some("session-a"),
            worker_filter: Some(Some("worker-a")),
            limit: 64,
            ..CandidateFilter::default()
        },
    )
    .expect("worker-filter query");
    assert!(
        filtered.0.is_empty(),
        "workerless row must not match worker filter"
    );

    // Missing rows are not synthesized: source B has only its own one event.
    let rows_b = query_candidate_rows(
        &archive,
        D08R_SOURCE_B,
        Some("session-b"),
        &[owner_b],
        false,
        64,
    )
    .expect("source B query");
    assert_eq!(rows_b.0.len(), 1);
    assert_eq!(rows_b.0[0].event_id, "scope-event-b");
    archive.check_integrity().expect("scope integrity");
}

// ---------------------------------------------------------------------------
// A04 candidate-bound faults: kill, disk-full, interruption/recovery
// ---------------------------------------------------------------------------

fn fault_admit_batch() -> ObservationBatch {
    make_batch(
        D08R_SOURCE_A,
        None,
        "fault-cursor",
        vec![usage_row(
            "fault-admit-event",
            0,
            "session-fault",
            None,
            BASE_TIME_NS + 50_000,
            Some(11),
            Some(13),
        )],
    )
}

fn fault_telemetry_observation(revision: u32) -> StoredObservation {
    StoredObservation {
        event_id: "otlp:0123456789abcdef0123456789abcdef:0123456789abcdef".into(),
        revision,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some("session-telemetry".into()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: BASE_TIME_NS + 60_000 + u64::from(revision),
        kind: ObservationKind::TraceSpan(TraceSpan {
            trace_id: "0123456789abcdef0123456789abcdef".into(),
            span_id: "0123456789abcdef".into(),
            parent_span_id: None,
            target_source_id: None,
            target_operation_id: None,
            started_at_unix_ns: BASE_TIME_NS + 59_000,
            status: TraceStatus::Ok,
        }),
    }
}

fn fault_telemetry_batch() -> ObservationBatch {
    make_batch(
        "otlp.fixture-d08r",
        None,
        "telemetry-cursor",
        vec![fault_telemetry_observation(0)],
    )
}

fn fault_telemetry_binding() -> TelemetryBinding {
    TelemetryBinding {
        source_id: ExtensionId::parse("otlp.fixture-d08r").expect("telemetry source"),
        native_source_id: None,
    }
}

fn fault_telemetry_grant(archive: &mut CandidateStore) -> GrantHandle {
    let binding = fault_telemetry_binding();
    let scope = binding.grant_scope().expect("telemetry payload scope");
    let nonce: [u8; 16] = Sha256::digest(b"d08r:fault:telemetry:payload")[..16]
        .try_into()
        .expect("sha256 prefix");
    archive
        .persist_content_grant(&scope, 1, nonce)
        .expect("telemetry payload content grant")
}

fn fault_telemetry_payloads() -> Vec<TelemetryPayloadRecord> {
    vec![TelemetryPayloadRecord {
        event_id: "otlp:0123456789abcdef0123456789abcdef:0123456789abcdef".into(),
        payload: TelemetryPayload {
            input: Some("fault-telemetry-input".into()),
            output: Some("fault-telemetry-output".into()),
        },
    }]
}

fn candidate_payload_binding(source: &str) -> TelemetryBinding {
    TelemetryBinding {
        source_id: ExtensionId::parse(source).expect("telemetry source id"),
        native_source_id: None,
    }
}

fn candidate_payload_grant(
    archive: &mut CandidateStore,
    binding: &TelemetryBinding,
    label: &str,
) -> GrantHandle {
    let scope = binding
        .grant_scope()
        .expect("telemetry payload grant scope");
    let nonce: [u8; 16] =
        Sha256::digest(format!("{label}:{}", binding.source_id.as_str()).as_bytes())[..16]
            .try_into()
            .expect("sha256 prefix");
    archive
        .persist_content_grant(&scope, 1, nonce)
        .expect("explicit telemetry payload grant")
}

fn candidate_payload_batch(
    source: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    revision: u32,
) -> ObservationBatch {
    make_batch(
        source,
        expected_cursor,
        next_cursor,
        vec![fault_telemetry_observation(revision)],
    )
}

fn source_distinct_payload(seed: u8) -> TelemetryPayloadRecord {
    let text = |offset: u8| {
        let mut state = u64::from(seed.wrapping_add(offset)) + 1;
        (0..2048)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                char::from(b'!' + ((state >> 32) % 94) as u8)
            })
            .collect::<String>()
    };
    TelemetryPayloadRecord {
        event_id: "otlp:0123456789abcdef0123456789abcdef:0123456789abcdef".into(),
        payload: TelemetryPayload {
            input: Some(text(0)),
            output: Some(text(17)),
        },
    }
}

#[test]
fn v2_d08r_telemetry_payload_grants_are_explicit_and_source_isolated() {
    let scratch = Scratch::new("d08r-payload-owner-isolation");
    let db = scratch.root.join("candidate.sqlite");
    let mut archive = CandidateStore::create_fresh(&db).expect("create payload candidate");
    let source_a = "otlp.fixture-d08r";
    let source_b = "otlp.fixture-d08r-b";
    let binding_a = candidate_payload_binding(source_a);
    let binding_b = candidate_payload_binding(source_b);
    let batch_a = candidate_payload_batch(source_a, None, "payload-cursor-a", 0);
    let batch_b = candidate_payload_batch(source_b, None, "payload-cursor-b", 0);
    let payload_a = source_distinct_payload(3);
    let payload_b = source_distinct_payload(19);

    assert!(
        archive
            .admit_telemetry_batch(&batch_a, &binding_a, std::slice::from_ref(&payload_a), None)
            .is_err(),
        "payload admission without an explicit grant must fail"
    );

    let metadata_scope = MetadataGrantScope::new(
        binding_a.source_id.clone(),
        MetadataGrantKind::Usage,
        fingerprint("d08r:payload:wrong-kind"),
    );
    let wrong_kind = archive
        .persist_metadata_grant(
            &metadata_scope,
            1,
            candidate_grant_nonce("d08r:payload:wrong-kind"),
        )
        .expect("wrong-kind grant");
    assert!(
        archive
            .admit_telemetry_batch(
                &batch_a,
                &binding_a,
                std::slice::from_ref(&payload_a),
                Some(&wrong_kind)
            )
            .is_err(),
        "metadata grant must not authorize telemetry payloads"
    );

    let grant_a = candidate_payload_grant(&mut archive, &binding_a, "d08r:payload:source-a");
    let grant_b = candidate_payload_grant(&mut archive, &binding_b, "d08r:payload:source-b");
    assert!(
        archive
            .admit_telemetry_batch(
                &batch_a,
                &binding_a,
                std::slice::from_ref(&payload_a),
                Some(&grant_b)
            )
            .is_err(),
        "grant for another source must not authorize this payload"
    );
    let mut mismatched_fingerprint = grant_a.clone();
    mismatched_fingerprint.source_fingerprint = [0xA5; 32];
    assert!(
        archive
            .admit_telemetry_batch(
                &batch_a,
                &binding_a,
                std::slice::from_ref(&payload_a),
                Some(&mismatched_fingerprint),
            )
            .is_err(),
        "grant with a mismatched source binding must fail"
    );
    let empty_rows: i64 = archive
        .diagnostic_connection()
        .query_row("SELECT COUNT(*) FROM d14_payloads", [], |row| row.get(0))
        .expect("count rejected payload rows");
    assert_eq!(
        empty_rows, 0,
        "rejected authorization must not persist frames"
    );

    assert!(matches!(
        archive
            .admit_telemetry_batch(
                &batch_a,
                &binding_a,
                std::slice::from_ref(&payload_a),
                Some(&grant_a)
            )
            .expect("source A payload commit"),
        AdmissionOutcome::Committed { .. }
    ));
    assert!(matches!(
        archive
            .admit_telemetry_batch(
                &batch_b,
                &binding_b,
                std::slice::from_ref(&payload_b),
                Some(&grant_b)
            )
            .expect("source B payload commit"),
        AdmissionOutcome::Committed { .. }
    ));
    let stored: (i64, i64, i64, i64) = archive
        .diagnostic_connection()
        .query_row(
            "SELECT COUNT(*), COUNT(DISTINCT source_key), COUNT(DISTINCT grant_access_domain),
                    COUNT(DISTINCT frame_digest) FROM d14_payloads",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("source-distinct payload inventory");
    assert_eq!(
        stored,
        (2, 2, 2, 2),
        "each source/grant must own a distinct frame row"
    );
    assert_eq!(
        archive
            .read_telemetry_payload(&binding_a, &payload_a.event_id, &grant_a)
            .expect("read source A"),
        Some(payload_a.payload.clone())
    );
    assert_eq!(
        archive
            .read_telemetry_payload(&binding_b, &payload_b.event_id, &grant_b)
            .expect("read source B"),
        Some(payload_b.payload.clone())
    );
    assert!(
        archive
            .read_telemetry_payload(&binding_a, &payload_a.event_id, &grant_b)
            .is_err(),
        "cross-source grant must not read another source payload"
    );

    archive
        .revoke_grant_handle(&grant_a)
        .expect("revoke source A payload grant");
    assert!(
        archive
            .read_telemetry_payload(&binding_a, &payload_a.event_id, &grant_a)
            .is_err(),
        "revocation must deny payload reads"
    );
    let retained_rows: i64 = archive
        .diagnostic_connection()
        .query_row("SELECT COUNT(*) FROM d14_payloads", [], |row| row.get(0))
        .expect("count revoked rows");
    assert_eq!(
        retained_rows, 2,
        "revocation must not implicitly delete payloads"
    );
    archive.check_integrity().expect("revoked row integrity");
}

#[test]
fn v2_d08r_telemetry_payload_rejects_same_source_event_and_request_reassociation() {
    let scratch = Scratch::new("d08r-payload-event-request-association");
    let db = scratch.root.join("candidate.sqlite");
    let source = "otlp.fixture-d08r";
    let binding = candidate_payload_binding(source);
    let batch_a = candidate_payload_batch(source, None, "payload-cursor-a", 0);
    let payload_a = source_distinct_payload(29);
    let mut observation_b = fault_telemetry_observation(0);
    let event_b = "otlp:0123456789abcdef0123456789abcdef:fedcba9876543210";
    observation_b.event_id = event_b.into();
    if let ObservationKind::TraceSpan(span) = &mut observation_b.kind {
        span.span_id = "fedcba9876543210".into();
    }
    let batch_b = make_batch(
        source,
        Some("payload-cursor-a"),
        "payload-cursor-b",
        vec![observation_b],
    );
    let mut archive = CandidateStore::create_fresh(&db).expect("create mapping candidate");
    let grant = candidate_payload_grant(&mut archive, &binding, "d08r:payload:mapping");
    archive
        .admit_telemetry_batch(
            &batch_a,
            &binding,
            std::slice::from_ref(&payload_a),
            Some(&grant),
        )
        .expect("admit first source batch and payload");
    archive
        .admit_telemetry_batch(&batch_b, &binding, &[], None)
        .expect("admit second same-source batch");

    let changed = archive
        .diagnostic_connection()
        .execute(
            "UPDATE d14_payloads SET event_id = ?1 WHERE event_id = ?2",
            rusqlite::params![event_b, payload_a.event_id],
        )
        .expect("reassociate payload to other same-source event");
    assert_eq!(changed, 1);
    assert!(
        archive.check_integrity().is_err(),
        "integrity must reject payload reassociation to another same-source event"
    );
    assert!(
        archive
            .read_telemetry_payload(&binding, event_b, &grant)
            .is_err(),
        "authorized read must reject payload reassociation to another same-source event"
    );

    archive
        .diagnostic_connection()
        .execute(
            "UPDATE d14_payloads SET event_id = ?1 WHERE event_id = ?2",
            rusqlite::params![payload_a.event_id, event_b],
        )
        .expect("restore payload event association");
    archive
        .diagnostic_connection()
        .execute(
            "UPDATE d14_payloads SET request_id = ?1 WHERE event_id = ?2",
            rusqlite::params![batch_b.request_id, payload_a.event_id],
        )
        .expect("reassociate payload to another same-source request");
    assert!(
        archive.check_integrity().is_err(),
        "integrity must reject payload reassociation to another same-source request"
    );
    assert!(
        archive
            .read_telemetry_payload(&binding, &payload_a.event_id, &grant)
            .is_err(),
        "authorized read must reject payload reassociation to another same-source request"
    );
}

#[test]
fn v2_d08r_telemetry_payload_replay_correction_tamper_and_restore() {
    let scratch = Scratch::new("d08r-payload-replay-restore");
    let db = scratch.root.join("candidate.sqlite");
    let backup = scratch.root.join("payload-backup.sqlite");
    let tampered = scratch.root.join("payload-tampered.sqlite");
    let source = "otlp.fixture-d08r";
    let binding = candidate_payload_binding(source);
    let batch = candidate_payload_batch(source, None, "payload-cursor-original", 0);
    let payload = source_distinct_payload(31);
    let mut archive = CandidateStore::create_fresh(&db).expect("create payload replay candidate");
    let grant = candidate_payload_grant(&mut archive, &binding, "d08r:payload:replay");

    assert!(matches!(
        archive
            .admit_telemetry_batch(
                &batch,
                &binding,
                std::slice::from_ref(&payload),
                Some(&grant)
            )
            .expect("initial payload commit"),
        AdmissionOutcome::Committed { .. }
    ));
    let counts_after_commit = archive
        .diagnostic_connection()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM d14_admitted_batches), (SELECT COUNT(*) FROM d14_payloads)",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .expect("initial payload counts");
    assert!(matches!(
        archive
            .admit_telemetry_batch(
                &batch,
                &binding,
                std::slice::from_ref(&payload),
                Some(&grant)
            )
            .expect("exact payload replay"),
        AdmissionOutcome::Replay { .. }
    ));
    assert_eq!(
        archive
            .diagnostic_connection()
            .query_row(
                "SELECT (SELECT COUNT(*) FROM d14_admitted_batches), (SELECT COUNT(*) FROM d14_payloads)",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .expect("replay counts"),
        counts_after_commit,
        "exact replay must not duplicate frame rows"
    );

    let correction = candidate_payload_batch(
        source,
        Some("payload-cursor-original"),
        "payload-cursor-corrected",
        1,
    );
    assert!(matches!(
        archive
            .admit_telemetry_batch(&correction, &binding, &[], None)
            .expect("metadata correction without changing payload grant"),
        AdmissionOutcome::Committed { .. }
    ));
    assert_eq!(
        archive
            .read_telemetry_payload(&binding, &payload.event_id, &grant)
            .expect("read original attached payload"),
        Some(payload.payload.clone()),
        "correction must retain the original attached payload revision"
    );
    archive
        .check_integrity()
        .expect("payload integrity before backup");
    checkpoint_truncate(archive.diagnostic_connection(), "payload restore setup")
        .expect("checkpoint payload db");
    drop(archive);

    candidate_backup_preflight(&db, &backup).expect("payload backup/restore preflight");
    let restored = CandidateStore::open_existing(&backup).expect("open restored payload candidate");
    assert_eq!(
        restored
            .read_telemetry_payload(&binding, &payload.event_id, &grant)
            .expect("restored payload read"),
        Some(payload.payload.clone()),
        "backup/restore must preserve the attached payload frame"
    );
    restored
        .check_integrity()
        .expect("restored payload integrity");
    drop(restored);

    copy_family(&backup, &tampered).expect("copy payload tamper target");
    let connection = Connection::open(&tampered).expect("open tampered payload copy");
    let changed = connection
        .execute(
            "UPDATE d14_payloads SET payload_frame = zeroblob(length(payload_frame)) WHERE event_id = ?1",
            [&payload.event_id],
        )
        .expect("tamper payload frame");
    assert_eq!(changed, 1, "tamper must target exactly one frame");
    drop(connection);
    let tampered_store = CandidateStore::open_existing(&tampered).expect("open tampered candidate");
    assert!(
        tampered_store.check_integrity().is_err(),
        "integrity must reject frame tampering"
    );
    assert!(
        tampered_store
            .read_telemetry_payload(&binding, &payload.event_id, &grant)
            .is_err(),
        "authorized read must reject frame tampering"
    );
    assert!(
        candidate_backup_preflight(&tampered, &scratch.root.join("tampered-backup.sqlite"))
            .is_err()
    );
}

#[test]
fn v2_d14_candidate_counts_report_uncompressed_telemetry_payload_bytes() {
    let scratch = Scratch::new("d14-candidate-payload-count");
    let db = scratch.root.join("candidate.sqlite");
    let source = "otlp.fixture-d08r";
    let binding = candidate_payload_binding(source);
    let batch = candidate_payload_batch(source, None, "payload-count-cursor", 0);
    let payload = TelemetryPayloadRecord {
        event_id: "otlp:0123456789abcdef0123456789abcdef:0123456789abcdef".into(),
        payload: TelemetryPayload {
            input: Some("compressible-payload".repeat(102)),
            output: Some("compressible-payload".repeat(102)),
        },
    };
    let mut archive = CandidateStore::create_fresh(&db).expect("create payload count candidate");
    let grant = candidate_payload_grant(&mut archive, &binding, "d14:payload-count");
    archive
        .admit_telemetry_batch(
            &batch,
            &binding,
            std::slice::from_ref(&payload),
            Some(&grant),
        )
        .expect("admit compressed telemetry payload");

    let (uncompressed_len, frame_len): (i64, i64) = archive
        .diagnostic_connection()
        .query_row(
            "SELECT uncompressed_len, length(payload_frame) FROM d14_payloads",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read candidate payload lengths");
    assert!(
        frame_len < uncompressed_len,
        "fixture must exercise a compressed frame"
    );

    let counts = super::collect_candidate_counts(&archive).expect("collect candidate counts");
    assert_eq!(counts["payload_rows"].as_i64(), Some(1));
    assert_eq!(counts["payload_raw_bytes"].as_i64(), Some(uncompressed_len));
}

#[test]
fn v2_d08r_telemetry_payload_decode_limit_is_inclusive_and_bounded() {
    let exact = vec![b'x'; MAX_TELEMETRY_PAYLOAD_UNCOMPRESSED_BYTES];
    let frame = encode_telemetry_payload_frame(&exact).expect("encode exact decode limit");
    assert!(
        frame.len() <= 32_768,
        "exact-limit frame must remain compressed-bound safe"
    );
    let bytes = decode_telemetry_payload_frame(
        &frame,
        exact.len(),
        &telemetry_payload_digest(&exact),
        &telemetry_frame_digest(&frame),
    )
    .expect("decode exact payload limit");
    assert_eq!(bytes, exact, "exact limit must round-trip losslessly");

    let one_over = vec![b'x'; MAX_TELEMETRY_PAYLOAD_UNCOMPRESSED_BYTES + 1];
    let one_over_frame =
        zstd::stream::encode_all(one_over.as_slice(), 3).expect("encode one-over fixture");
    assert!(
        decode_telemetry_payload_frame(
            &one_over_frame,
            one_over.len(),
            &telemetry_payload_digest(&one_over),
            &telemetry_frame_digest(&one_over_frame),
        )
        .expect_err("one byte over decode limit must fail")
        .contains("decode bound")
    );
}

#[test]
fn v2_d08r_telemetry_payload_rejects_oversize_stored_frame_before_rust_copy() {
    let scratch = Scratch::new("d08r-payload-precopy-bound");
    let source = "otlp.fixture-d08r";
    let binding = candidate_payload_binding(source);
    let batch = candidate_payload_batch(source, None, "payload-cursor-a", 0);
    let payload = source_distinct_payload(31);
    let mut archive = CandidateStore::create_fresh(&scratch.root.join("candidate.sqlite"))
        .expect("create payload candidate");
    let grant = candidate_payload_grant(&mut archive, &binding, "d08r:payload:precopy");
    archive
        .admit_telemetry_batch(
            &batch,
            &binding,
            std::slice::from_ref(&payload),
            Some(&grant),
        )
        .expect("admit valid payload");
    assert_eq!(
        archive
            .read_telemetry_payload(&binding, &payload.event_id, &grant)
            .unwrap(),
        Some(payload.payload.clone())
    );

    let connection = archive.diagnostic_connection();
    connection
        .pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    let oversized = 1_048_576i64;
    assert_eq!(
        connection
            .execute(
                "UPDATE d14_payloads SET payload_frame = zeroblob(?1)",
                [oversized]
            )
            .unwrap(),
        1
    );
    connection
        .pragma_update(None, "ignore_check_constraints", false)
        .unwrap();
    let (result, work) =
        alloc::measure(|| archive.read_telemetry_payload(&binding, &payload.event_id, &grant));
    assert!(result.unwrap_err().contains("stored frame bounds"));
    assert!(
        work.peak_delta_bytes < oversized as u64,
        "oversize BLOB must not be copied into Rust: {work:?}"
    );
    let replay_error = archive
        .admit_telemetry_batch(
            &batch,
            &binding,
            std::slice::from_ref(&payload),
            Some(&grant),
        )
        .expect_err("replayed admission must reject the same stored frame");
    assert!(
        replay_error.contains("stored frame bounds"),
        "{replay_error}"
    );
    assert!(archive.check_integrity().is_err());
}

#[test]
fn v2_d08r_external_exact_replay_streams_and_checks_later_blocks() {
    let scratch = Scratch::new("d08r-external-replay-stream");
    let mut archive = CandidateStore::create_fresh(&scratch.root.join("candidate.sqlite")).unwrap();
    let session = "session-replay-stream";
    let grant = persist_tool_grant(
        &mut archive,
        D08R_SOURCE_A,
        "d08r:replay:stream",
        &[session],
    )
    .unwrap();
    let handle = grant.session_handle(Some(session.to_owned()));
    let append = |archive: &mut CandidateStore, index: usize| {
        let rows = (0..32)
            .map(|row| {
                tool_row(
                    &format!("stream-{index}-{row}"),
                    0,
                    session,
                    BASE_TIME_NS + (index * 32 + row) as u64,
                    "succeeded",
                )
            })
            .collect();
        let previous = (index > 0).then(|| format!("stream-{}", index - 1));
        let batch = make_batch(
            D08R_SOURCE_A,
            previous.as_deref(),
            &format!("stream-{index}"),
            rows,
        );
        admit_committed(archive, &batch).unwrap();
        archive
            .compact_grant(&grant.handle, &[Some(session.to_owned())])
            .unwrap();
    };
    append(&mut archive, 0);
    let source_key = candidate_source_key(&archive, D08R_SOURCE_A).unwrap();
    let measure = |archive: &CandidateStore| {
        let (result, work) =
            alloc::measure(|| archive.exact_replay(&handle, source_key, "stream-0-0", 0));
        assert!(matches!(
            result.unwrap(),
            Some(CandidateReplay::Archived { .. })
        ));
        work.peak_delta_bytes
    };
    let one_block_peak = measure(&archive);
    for index in 1..16 {
        append(&mut archive, index);
    }
    let connection = archive.diagnostic_connection();
    let block_count: i64 = connection
        .query_row("SELECT count(*) FROM d10_compact_blocks", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(block_count, 16);
    let many_block_peak = measure(&archive);
    assert!(
        many_block_peak < one_block_peak + 32_768,
        "Rust peak should not grow by retaining prior blocks: {one_block_peak} → {many_block_peak}"
    );
    assert!(
        archive
            .exact_replay(&handle, source_key, "missing", 0)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        connection
            .execute(
                "UPDATE d10_compact_blocks SET frame = zeroblob(length(frame))
         WHERE block_id = (SELECT max(block_id) FROM d10_compact_blocks)",
                [],
            )
            .unwrap(),
        1
    );
    assert!(
        archive
            .exact_replay(&handle, source_key, "stream-0-0", 0)
            .is_err(),
        "an early hit must not hide a corrupt later block"
    );
}

fn fault_compact_rows() -> Vec<StoredObservation> {
    vec![
        usage_row(
            "fault-compact-1",
            0,
            "session-fault",
            None,
            BASE_TIME_NS + 70_000,
            Some(1),
            Some(2),
        ),
        usage_row(
            "fault-compact-2",
            0,
            "session-fault",
            None,
            BASE_TIME_NS + 70_100,
            Some(3),
            Some(4),
        ),
        usage_row(
            "fault-compact-3",
            0,
            "session-fault",
            None,
            BASE_TIME_NS + 70_200,
            Some(5),
            Some(6),
        ),
        usage_row(
            "fault-compact-4",
            0,
            "session-fault",
            None,
            BASE_TIME_NS + 70_300,
            Some(7),
            Some(8),
        ),
    ]
}

#[test]
#[ignore]
fn v2_d08r_fault_child_action() {
    let Ok(action) = env::var(FAULT_ACTION_ENV) else {
        return;
    };
    let db = PathBuf::from(env::var(FAULT_DB_ENV).expect("fault db path"));
    let mut archive = CandidateStore::open_existing(&db).expect("fault child open candidate");
    match action.as_str() {
        "admit" => {
            let batch = fault_admit_batch();
            let _ = archive.admit_batch(&batch);
            panic!("admit fault point did not pause");
        }
        "telemetry" => {
            let batch = fault_telemetry_batch();
            let binding = fault_telemetry_binding();
            let payloads = fault_telemetry_payloads();
            let grant = fault_telemetry_grant(&mut archive);
            let _ = archive.admit_telemetry_batch(&batch, &binding, &payloads, Some(&grant));
            panic!("telemetry fault point did not pause");
        }
        "compact" => {
            let grant = persist_usage_grant(
                &mut archive,
                D08R_SOURCE_A,
                "d08r:fault:compact",
                &["session-fault"],
            )
            .expect("fault compact grant");
            let result = archive.compact_grant(&grant.handle, &[Some("session-fault".to_owned())]);
            panic!("compact fault point did not pause: {result:?}");
        }
        "compact-before-transaction" => {
            let grant = persist_usage_grant(
                &mut archive,
                D08R_SOURCE_A,
                "d08r:fault:compact",
                &["session-fault"],
            )
            .expect("fault compact transaction race grant");
            let error = archive
                .compact_grant(&grant.handle, &[Some("session-fault".to_owned())])
                .expect_err("resumed revoked compaction must fail");
            assert!(
                error.contains("D10 persisted grant changed"),
                "unexpected resumed revoked compaction error: {error}"
            );
        }
        other => panic!("unknown fault action {other}"),
    }
}

fn spawn_fault_child_paused(
    point: &str,
    action: &str,
    db: &Path,
    marker_base: &Path,
) -> Result<std::process::Child, String> {
    let marker = format!("{}.{point}", marker_base.display());
    let _ = fs::remove_file(&marker);
    let _ = fs::remove_file(format!("{marker}.release"));
    let mut child = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .args([
            "--ignored",
            FAULT_CHILD_FILTER,
            "--nocapture",
            "--test-threads=1",
        ])
        .env(FAULT_ACTION_ENV, action)
        .env(FAULT_DB_ENV, db)
        .env("AGENTURM_V2_D08R_FAULT_POINT", point)
        .env("AGENTURM_V2_D08R_FAULT_MARKER", marker_base)
        .env("AGENTURM_V2_D08R_FAULT_RELEASE", marker_base)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("spawn fault child {point}: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if Path::new(&marker).exists() {
            break;
        }
        if let Some(status) = child
            .try_wait()
            .map_err(|e| format!("wait fault child early {point}: {e}"))?
        {
            return Err(format!(
                "fault child {point} exited before marker with status {status:?}"
            ));
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("timed out waiting for fault marker {point}"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(child)
}

fn spawn_fault_child(
    point: &str,
    action: &str,
    db: &Path,
    marker_base: &Path,
) -> Result<std::process::ExitStatus, String> {
    let mut child = spawn_fault_child_paused(point, action, db, marker_base)?;
    child
        .kill()
        .map_err(|e| format!("kill fault child {point}: {e}"))?;
    let status = child
        .wait()
        .map_err(|e| format!("wait killed fault child {point}: {e}"))?;
    Ok(status)
}

fn release_fault_child(point: &str, marker_base: &Path) -> Result<(), String> {
    let release = format!("{}.{point}.release", marker_base.display());
    fs::write(&release, b"release").map_err(|e| format!("write fault release {point}: {e}"))
}

fn wait_fault_child(
    mut child: std::process::Child,
    point: &str,
) -> Result<std::process::ExitStatus, String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| format!("wait fault child {point}: {e}"))?
        {
            return Ok(status);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("timed out waiting for fault child {point}"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn assert_killed_after_marker(
    point: &str,
    action: &str,
    db: &Path,
    marker_base: &Path,
) -> Result<(), String> {
    let status = spawn_fault_child(point, action, db, marker_base)?;
    if status.signal() != Some(9) {
        return Err(format!(
            "fault child {point} was not SIGKILLed: status={status:?}"
        ));
    }
    Ok(())
}

fn assert_compacted_rows_once(
    archive: &CandidateStore,
    owners: &[EvidenceOwner],
) -> Result<(), String> {
    let (rows, _) = query_candidate_rows(
        archive,
        D08R_SOURCE_A,
        Some("session-fault"),
        owners,
        false,
        64,
    )?;
    let expected: BTreeSet<String> = (1..=4)
        .map(|index| format!("fault-compact-{index}"))
        .collect();
    let actual: BTreeSet<String> = rows.iter().map(|row| row.event_id.clone()).collect();
    if rows.len() != 4 || actual != expected {
        return Err(format!(
            "compacted rows mismatch: len={} actual={actual:?}",
            rows.len()
        ));
    }
    Ok(())
}

#[test]
fn v2_d08r_a04_candidate_kill_interruption_and_recovery_races() {
    // Admission kill before commit: no accepted checkpoint, retry commits once.
    for point in ["admit-before-commit", "admit-after-commit"] {
        let scratch = Scratch::new("d08r-a04-admit-kill");
        let db = scratch.root.join("candidate.sqlite");
        let marker = scratch.root.join("marker");
        let mut archive = CandidateStore::create_fresh(&db).expect("create admit kill candidate");
        let grant = persist_usage_grant(
            &mut archive,
            D08R_SOURCE_A,
            "d08r:fault:admit",
            &["session-fault"],
        )
        .expect("admit kill grant");
        checkpoint_truncate(archive.diagnostic_connection(), "admit fault setup")
            .expect("checkpoint");
        drop(archive);
        assert_killed_after_marker(point, "admit", &db, &marker).expect("kill admit child");

        let mut reopened = CandidateStore::open_existing(&db).expect("reopen after admit kill");
        reopened
            .check_integrity()
            .expect("integrity after admit kill");
        let batch = fault_admit_batch();
        if point == "admit-before-commit" {
            assert_eq!(
                reopened.fixture_cursor(D08R_SOURCE_A).expect("cursor"),
                None,
                "pre-commit kill must not advance cursor"
            );
            assert_eq!(
                candidate_counts(&reopened).expect("counts"),
                (0, 0, 0, 0, 0),
                "pre-commit kill must not persist batches or rows"
            );
            admit_committed(&mut reopened, &batch).expect("retry commit once");
        } else {
            assert_eq!(
                reopened.fixture_cursor(D08R_SOURCE_A).expect("cursor"),
                Some("fault-cursor".to_owned()),
                "post-commit kill must preserve committed cursor"
            );
            assert_eq!(
                candidate_counts(&reopened).expect("counts"),
                (1, 1, 0, 0, 0),
                "post-commit kill must preserve exactly one admitted batch"
            );
            assert!(matches!(
                reopened.admit_batch(&batch).expect("replay after kill"),
                AdmissionOutcome::Replay { .. }
            ));
        }
        assert_eq!(
            reopened.fixture_cursor(D08R_SOURCE_A).expect("cursor"),
            Some("fault-cursor".to_owned())
        );
        let counts = candidate_counts(&reopened).expect("counts");
        assert_eq!(counts.0, 1, "exactly one admitted batch");
        assert_eq!(counts.1, 1, "exactly one hot row");
        assert!(matches!(
            reopened.admit_batch(&batch).expect("second replay"),
            AdmissionOutcome::Replay { .. }
        ));
        assert_eq!(candidate_counts(&reopened).expect("counts"), counts);
        let owner = grant
            .owner(&reopened, Some("session-fault".into()))
            .expect("owner");
        let (rows, _) = query_candidate_rows(
            &reopened,
            D08R_SOURCE_A,
            Some("session-fault"),
            &[owner],
            false,
            16,
        )
        .expect("query admitted row");
        assert_eq!(rows.len(), 1);
        reopened
            .check_integrity()
            .expect("admit kill final integrity");
    }

    // Telemetry admission kill before/after commit: no duplicated payload rows.
    for point in ["telemetry-before-commit", "telemetry-after-commit"] {
        let scratch = Scratch::new("d08r-a04-telemetry-kill");
        let db = scratch.root.join("candidate.sqlite");
        let marker = scratch.root.join("marker");
        let archive = CandidateStore::create_fresh(&db).expect("create telemetry kill candidate");
        checkpoint_truncate(archive.diagnostic_connection(), "telemetry fault setup")
            .expect("checkpoint");
        drop(archive);
        assert_killed_after_marker(point, "telemetry", &db, &marker).expect("kill telemetry child");

        let mut reopened = CandidateStore::open_existing(&db).expect("reopen telemetry kill");
        reopened
            .check_integrity()
            .expect("telemetry kill integrity");
        let batch = fault_telemetry_batch();
        let binding = fault_telemetry_binding();
        let payloads = fault_telemetry_payloads();
        let grant = fault_telemetry_grant(&mut reopened);
        let counts_before_retry = candidate_counts(&reopened).expect("telemetry counts");
        if point == "telemetry-before-commit" {
            assert_eq!(counts_before_retry, (0, 0, 0, 0, 0));
            assert!(
                matches!(
                    reopened
                        .admit_telemetry_batch(&batch, &binding, &payloads, Some(&grant))
                        .expect("retry telemetry commit"),
                    AdmissionOutcome::Committed { inserted: 1, .. }
                ),
                "retry must commit telemetry batch once"
            );
        } else {
            assert_eq!(counts_before_retry, (1, 1, 1, 0, 0));
            assert!(
                matches!(
                    reopened
                        .admit_telemetry_batch(&batch, &binding, &payloads, Some(&grant))
                        .expect("replay telemetry after commit"),
                    AdmissionOutcome::Replay { .. }
                ),
                "retry after committed telemetry must replay"
            );
        }
        let counts_after = candidate_counts(&reopened).expect("telemetry counts after");
        assert_eq!(counts_after, (1, 1, 1, 0, 0));
        assert!(matches!(
            reopened
                .admit_telemetry_batch(&batch, &binding, &payloads, Some(&grant))
                .expect("second telemetry replay"),
            AdmissionOutcome::Replay { .. }
        ));
        assert_eq!(candidate_counts(&reopened).expect("counts"), counts_after);
        reopened
            .check_integrity()
            .expect("telemetry final integrity");
    }

    // Compaction/recovery kill points: journal before blocks, blocks before
    // recovery, and recovery before commit. Each reopen must preserve the
    // four events exactly once with no journal residue.
    for point in [
        "compact-after-journal",
        "compact-after-blocks",
        "recovery-before-commit",
    ] {
        let scratch = Scratch::new("d08r-a04-compact-kill");
        let db = scratch.root.join("candidate.sqlite");
        let marker = scratch.root.join("marker");
        let mut archive = CandidateStore::create_fresh(&db).expect("create compact kill candidate");
        let grant = persist_usage_grant(
            &mut archive,
            D08R_SOURCE_A,
            "d08r:fault:compact",
            &["session-fault"],
        )
        .expect("compact kill grant");
        let batch = make_batch(D08R_SOURCE_A, None, "compact-cursor", fault_compact_rows());
        admit_committed(&mut archive, &batch).expect("admit compact rows");
        checkpoint_truncate(archive.diagnostic_connection(), "compact fault setup")
            .expect("checkpoint");
        drop(archive);
        assert_killed_after_marker(point, "compact", &db, &marker).expect("kill compact child");

        let mut reopened = CandidateStore::open_existing(&db).expect("reopen compact kill");
        reopened.check_integrity().expect("compact kill integrity");
        let expected_counts = if point == "compact-after-journal" {
            // No block was written before the kill: recovery must retain the
            // four hot rows and create no archive block/directory row.
            (1, 4, 0, 0, 0)
        } else {
            // Blocks were committed before the kill: reopen recovery must
            // publish the directory row and delete the hot rows exactly once.
            (1, 0, 0, 1, 1)
        };
        assert_eq!(
            candidate_counts(&reopened).expect("compact kill counts"),
            expected_counts,
            "unexpected counts after reopen for {point}"
        );
        let owner = grant
            .owner(&reopened, Some("session-fault".into()))
            .expect("compact owner");
        assert_compacted_rows_once(&reopened, std::slice::from_ref(&owner))
            .expect("rows exactly once after compact kill");
        let journal_count: i64 = reopened
            .diagnostic_connection()
            .query_row("SELECT COUNT(*) FROM d14_compaction_journal", [], |row| {
                row.get(0)
            })
            .expect("journal count");
        assert_eq!(journal_count, 0, "journal must be consumed on reopen");

        // Retry compaction and reopen again: idempotent, no duplication or
        // missed events.
        let grant_on_reopen = persist_usage_grant(
            &mut reopened,
            D08R_SOURCE_A,
            "d08r:fault:compact",
            &["session-fault"],
        )
        .expect("grant handle after reopen");
        let retry = reopened
            .compact_grant(&grant_on_reopen.handle, &[Some("session-fault".to_owned())])
            .expect("retry compaction after recovery");
        let expected_retry = if point == "compact-after-journal" {
            // Recovery consumed the empty journal; retry performs the first
            // actual archive of the four retained hot rows.
            (1, 4, 0, 0)
        } else {
            // Blocks were already committed; retry must be a no-op.
            (0, 0, 0, 0)
        };
        assert_eq!(
            (
                retry.blocks_written,
                retry.records_archived,
                retry.records_stayed_hot,
                retry.replayed_blocks,
            ),
            expected_retry,
            "retry after recovery must not duplicate archived blocks"
        );
        reopened.check_integrity().expect("retry compact integrity");
        assert_eq!(
            candidate_counts(&reopened).expect("retry compact counts"),
            (1, 0, 0, 1, 1),
            "retry must leave one archived block and no hot rows"
        );
        assert_compacted_rows_once(&reopened, std::slice::from_ref(&owner))
            .expect("rows exactly once after retry compact");
        drop(reopened);
        let reopened_again = CandidateStore::open_existing(&db).expect("second reopen");
        reopened_again
            .check_integrity()
            .expect("second reopen integrity");
        assert_eq!(
            candidate_counts(&reopened_again).expect("second reopen counts"),
            (1, 0, 0, 1, 1),
            "second reopen must preserve archived counts"
        );
        let owner_again = grant
            .owner(&reopened_again, Some("session-fault".into()))
            .expect("owner second reopen");
        assert_compacted_rows_once(&reopened_again, &[owner_again])
            .expect("rows exactly once after second reopen");
    }
}

#[test]
fn v2_d08r_a04_candidate_disk_full_rolls_back_and_rejected_checkpoints_hold() {
    let scratch = Scratch::new("d08r-a04-diskfull");
    let db = scratch.root.join("candidate.sqlite");
    let mut archive = CandidateStore::create_fresh(&db).expect("create disk-full candidate");
    let grant = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_A,
        "d08r:diskfull:usage",
        &["session-disk"],
    )
    .expect("disk-full grant");
    let seed_batch = make_batch(
        D08R_SOURCE_A,
        None,
        "seed-1",
        vec![usage_row(
            "seed-event",
            0,
            "session-disk",
            None,
            BASE_TIME_NS + 80_000,
            Some(1),
            Some(2),
        )],
    );
    admit_committed(&mut archive, &seed_batch).expect("seed admission");
    checkpoint_truncate(archive.diagnostic_connection(), "disk-full seed").expect("checkpoint");

    // Rejected checkpoints: wrong cursor and duplicate key leave persisted
    // logical table contents unchanged (row-value fingerprint; not SQLite/WAL
    // file metadata) and do not advance cursor or receipts.
    let baseline_fingerprint = candidate_state(&archive).expect("baseline state");
    let cursor_batch = make_batch(
        D08R_SOURCE_A,
        Some("wrong-cursor"),
        "rejected-cursor",
        vec![usage_row(
            "rejected-cursor-event",
            0,
            "session-disk",
            None,
            BASE_TIME_NS + 80_100,
            Some(3),
            Some(4),
        )],
    );
    let cursor_error = archive
        .admit_batch(&cursor_batch)
        .expect_err("wrong cursor must be rejected");
    assert!(
        cursor_error.contains("source cursor mismatch"),
        "unexpected cursor rejection: {cursor_error}"
    );
    assert_eq!(
        candidate_state(&archive).expect("state"),
        baseline_fingerprint
    );

    let duplicate_batch = ObservationBatch {
        request_id: "rejected-duplicate-request".into(),
        source_id: D08R_SOURCE_A.into(),
        expected_cursor: Some("seed-1".into()),
        next_cursor: "rejected-duplicate".into(),
        observations: vec![
            usage_row(
                "duplicate-event",
                0,
                "session-disk",
                None,
                BASE_TIME_NS + 80_200,
                Some(5),
                Some(6),
            ),
            usage_row(
                "duplicate-event",
                0,
                "session-disk",
                None,
                BASE_TIME_NS + 80_201,
                Some(7),
                Some(8),
            ),
        ],
    };
    let duplicate_error = archive
        .admit_batch(&duplicate_batch)
        .expect_err("duplicate event/revision must be rejected");
    assert!(
        duplicate_error.contains("duplicate event/revision"),
        "unexpected duplicate rejection: {duplicate_error}"
    );
    assert_eq!(
        candidate_state(&archive).expect("state"),
        baseline_fingerprint
    );
    assert_eq!(
        archive.fixture_cursor(D08R_SOURCE_A).expect("cursor"),
        Some("seed-1".to_owned())
    );

    // Disk-full admission: force SQLITE_FULL via max_page_count, verify full
    // rollback and exactly-once retry after the limit is lifted.
    let page_count: i64 = archive
        .diagnostic_connection()
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .expect("page count");
    archive
        .diagnostic_connection()
        .execute_batch(&format!("PRAGMA max_page_count = {page_count};"))
        .expect("cap pages");
    let before_disk_full = candidate_state(&archive).expect("state before disk full");
    let disk_rows: Vec<StoredObservation> = (0..2048)
        .map(|index| {
            usage_row(
                &format!("diskfull-{index:04}"),
                0,
                "session-disk",
                None,
                BASE_TIME_NS + 81_000 + index as u64,
                Some(index as u64),
                Some(index as u64 + 1),
            )
        })
        .collect();
    let disk_batch = make_batch(D08R_SOURCE_A, Some("seed-1"), "disk-cursor", disk_rows);
    let disk_error = archive
        .admit_batch(&disk_batch)
        .expect_err("disk-full admission must fail");
    assert!(
        disk_error.to_lowercase().contains("full")
            || disk_error.to_lowercase().contains("disk")
            || disk_error.contains("SQLITE_FULL"),
        "unexpected disk-full error: {disk_error}"
    );
    drop(archive);

    let mut reopened = CandidateStore::open_existing(&db).expect("reopen after disk full");
    reopened
        .check_integrity()
        .expect("integrity after disk full");
    assert_eq!(
        candidate_state(&reopened).expect("state after disk full"),
        before_disk_full,
        "disk-full admission must roll back every write"
    );
    assert_eq!(
        reopened.fixture_cursor(D08R_SOURCE_A).expect("cursor"),
        Some("seed-1".to_owned()),
        "disk-full admission must not advance cursor"
    );
    admit_committed(&mut reopened, &disk_batch).expect("retry disk-full batch once");
    assert_eq!(
        reopened.fixture_cursor(D08R_SOURCE_A).expect("cursor"),
        Some("disk-cursor".to_owned())
    );
    let after_commit = candidate_state(&reopened).expect("state after retry");
    assert!(matches!(
        reopened
            .admit_batch(&disk_batch)
            .expect("replay disk batch"),
        AdmissionOutcome::Replay { .. }
    ));
    assert_eq!(
        candidate_state(&reopened).expect("state after replay"),
        after_commit,
        "replayed disk-full retry must not duplicate actions"
    );
    let owner = grant
        .owner(&reopened, Some("session-disk".into()))
        .expect("disk-full owner");
    let snapshot = reopened.snapshot().expect("disk-full snapshot");
    let mut budgets = RangeReadBudgets::sparse();
    budgets.max_locator_work_units = 100_000;
    budgets.max_vm_steps = 10_000_000;
    budgets.max_pager_page_acquisitions = 10_000_000;
    let query = RangeHistoryQuery {
        limit: 64,
        snapshot_id: Some(snapshot.snapshot_id),
        source_id: Some(D08R_SOURCE_A),
        session_id: Some("session-disk"),
        turn_id: None,
        worker_filter: None,
        before: None,
        authorized_owners: &[owner],
        latest_revision_only: false,
        budgets,
    };
    let page_result = reopened
        .query_candidate_in(&query, snapshot, |_| true)
        .expect("query disk-full rows");
    assert!(matches!(page_result.coverage, RangeCoverage::Complete));
    assert_eq!(
        page_result.page.observations.len(),
        64,
        "disk-full page capped at requested limit"
    );
    assert!(page_result.page.has_more);
    let hot_count: i64 = reopened
        .diagnostic_connection()
        .query_row("SELECT COUNT(*) FROM d14_hot_rows", [], |row| row.get(0))
        .expect("hot count after disk full retry");
    assert_eq!(hot_count, 2049, "seed plus 2048 retried rows exactly once");
    eprintln!(
        "D08R_DISK_FULL_EVIDENCE page_rows=64 hot_count={hot_count} cursor={:?}",
        reopened.fixture_cursor(D08R_SOURCE_A).expect("cursor")
    );
    reopened
        .check_integrity()
        .expect("final disk-full integrity");
}

// ---------------------------------------------------------------------------
// D07 access, revocation, mixed backup/restore, corruption
// ---------------------------------------------------------------------------

fn setup_d07_archive(
    root: &Path,
    label: &str,
) -> Result<(PathBuf, CandidateGrant, String, i64), String> {
    let db = root.join(format!("{label}.sqlite"));
    let mut archive = CandidateStore::create_fresh(&db)?;
    let grant = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_A,
        &format!("d08r:d07:{label}"),
        &["session-1", "session-2", "session-3"],
    )?;
    let domain = archive
        .access_domain_for(&grant.handle)
        .map_err(|e| e.to_string())?;
    let batch1 = make_batch(
        D08R_SOURCE_A,
        None,
        "mixed-1",
        vec![
            usage_row(
                "mixed-a-1",
                0,
                "session-1",
                None,
                BASE_TIME_NS + 90_000,
                Some(1),
                Some(2),
            ),
            usage_row(
                "mixed-a-2",
                0,
                "session-1",
                None,
                BASE_TIME_NS + 90_100,
                Some(3),
                Some(4),
            ),
        ],
    );
    let batch2 = make_batch(
        D08R_SOURCE_A,
        Some("mixed-1"),
        "mixed-2",
        vec![
            usage_row(
                "mixed-b-1",
                0,
                "session-2",
                None,
                BASE_TIME_NS + 90_200,
                Some(5),
                Some(6),
            ),
            usage_row(
                "mixed-b-2",
                1,
                "session-2",
                None,
                BASE_TIME_NS + 90_300,
                Some(0),
                None,
            ),
        ],
    );
    admit_committed(&mut archive, &batch1)?;
    admit_committed(&mut archive, &batch2)?;
    let source_key = candidate_source_key(&archive, D08R_SOURCE_A)?;
    archive.compact_grant(&grant.handle, &[Some("session-1".to_owned())])?;
    checkpoint_truncate(archive.diagnostic_connection(), "D07 setup")?;
    archive.check_integrity()?;
    Ok((db, grant, domain, source_key))
}

#[test]
fn v2_d08r_d07_access_candidate_grant_revocation_backup_restore() {
    let scratch = Scratch::new("d08r-d07-access");
    let (db, grant_a, domain_a, source_key) =
        setup_d07_archive(&scratch.root, "access").expect("setup access archive");
    let restored_db = scratch.root.join("access-restored.sqlite");
    let mut archive = CandidateStore::open_existing(&db).expect("open access archive");

    // Two independent owners: setup archived grant A's block. Persist a fresh
    // distinct grant B and capture its owner/session handles, then revoke A
    // before B admits or compacts anything. The external locator map keeps
    // replay/conflict metadata without decoding revoked blocks, so B can still
    // archive, read, and replay its own evidence after A is revoked.
    let grant_b = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_A,
        "d08r:d07:access-b",
        &["session-3"],
    )
    .expect("fresh grant B");
    let domain_b = archive
        .access_domain_for(&grant_b.handle)
        .map_err(|e| e.to_string())
        .expect("domain B");
    assert_ne!(domain_a, domain_b);
    let owner_b = grant_b
        .owner(&archive, Some("session-3".into()))
        .expect("owner B");
    let replay_handle_b = grant_b.session_handle(Some("session-3".to_owned()));

    let owner_a1 = grant_a
        .owner(&archive, Some("session-1".into()))
        .expect("owner a1");
    let replay_handle_a1 = grant_a.session_handle(Some("session-1".to_owned()));
    assert!(
        matches!(
            archive
                .exact_replay(&replay_handle_a1, source_key, "mixed-a-1", 0)
                .expect("pre-revoke replay"),
            Some(CandidateReplay::Archived { .. })
        ),
        "archived replay must work before revocation"
    );
    let pre_rows = query_candidate_rows(
        &archive,
        D08R_SOURCE_A,
        Some("session-1"),
        std::slice::from_ref(&owner_a1),
        false,
        64,
    )
    .expect("pre-revoke read")
    .0;
    assert_eq!(pre_rows.len(), 2);

    // Revoke grant A: authenticate, query (even with pre-captured owner),
    // archive compaction, and exact replay all reject.
    assert!(grant_a.revoke(&mut archive).expect("revoke grant A"));
    assert!(matches!(
        archive.authenticate_session(&grant_a.handle, None),
        Err(CandidateError::GrantChanged)
    ));
    let query_error = query_candidate_rows(
        &archive,
        D08R_SOURCE_A,
        Some("session-1"),
        std::slice::from_ref(&owner_a1),
        false,
        64,
    )
    .expect_err("revoked owner query must fail");
    assert!(
        query_error.contains("GrantChanged")
            || query_error.contains("grant changed")
            || query_error.contains("revoked"),
        "unexpected revoked query error: {query_error}"
    );
    let compact_error = archive
        .compact_grant(&grant_a.handle, &[Some("session-2".to_owned())])
        .expect_err("revoked grant compaction must fail");
    assert!(
        compact_error.contains("grant changed") || compact_error.contains("revoked"),
        "unexpected revoked compaction error: {compact_error}"
    );
    let denied_replay = archive
        .exact_replay(&replay_handle_a1, source_key, "mixed-a-1", 0)
        .expect_err("revoked exact replay must fail");
    assert!(matches!(denied_replay, CandidateError::GrantChanged));
    let denied_replay_text = denied_replay.to_string();
    assert!(
        !denied_replay_text.contains("mixed-a-1") && !denied_replay_text.contains("mixed-a-2"),
        "revoked replay error must not reveal revoked content: {denied_replay_text}"
    );
    let revoked_scope = MetadataGrantScope::new(
        ExtensionId::parse(D08R_SOURCE_A).expect("source id"),
        MetadataGrantKind::Usage,
        fingerprint("d08r:d07:access"),
    );
    let repersist_error = archive
        .persist_metadata_grant(&revoked_scope, 1, candidate_grant_nonce("d08r:d07:access"))
        .expect_err("re-persisting a revoked grant must fail closed");
    assert!(
        repersist_error.contains("grant changed") || repersist_error.contains("revoked"),
        "unexpected revoked re-persist error: {repersist_error}"
    );
    let grant_a_enabled: i64 = archive
        .diagnostic_connection()
        .query_row(
            "SELECT enabled FROM d10_grants WHERE access_domain = ?1",
            [&domain_a],
            |row| row.get(0),
        )
        .expect("revoked A enabled flag");
    assert_eq!(grant_a_enabled, 0, "re-persist must not re-enable grant A");

    // Grant B still archives, reads, and replays its own scope without
    // decoding A's revoked block.
    let batch_b = make_batch(
        D08R_SOURCE_A,
        Some("mixed-2"),
        "mixed-3",
        vec![usage_row(
            "fresh-b-1",
            0,
            "session-3",
            None,
            BASE_TIME_NS + 91_000,
            Some(9),
            Some(10),
        )],
    );
    admit_committed(&mut archive, &batch_b).expect("admit fresh B evidence after A revocation");
    archive
        .compact_grant(&grant_b.handle, &[Some("session-3".to_owned())])
        .expect("compact fresh B evidence after A revocation");
    assert!(
        matches!(
            archive
                .exact_replay(&replay_handle_b, source_key, "fresh-b-1", 0)
                .expect("post-revoke B replay"),
            Some(CandidateReplay::Archived { .. })
        ),
        "B archived replay must work after A revocation"
    );
    let active_b = query_candidate_rows(
        &archive,
        D08R_SOURCE_A,
        Some("session-3"),
        std::slice::from_ref(&owner_b),
        false,
        64,
    )
    .expect("post-revoke B read")
    .0;
    assert_eq!(active_b.len(), 1);
    assert_eq!(active_b[0].event_id, "fresh-b-1");
    archive
        .check_integrity()
        .expect("revoked archive integrity");

    // Backup and restore preserve the revocation and mixed-tier rows.
    checkpoint_truncate(archive.diagnostic_connection(), "access backup").expect("checkpoint");
    drop(archive);
    d08::copy_sqlite_family(&db, &restored_db);
    d08::assert_quiescent_sqlite_copy(&restored_db);
    let mut restored = CandidateStore::open_existing(&restored_db).expect("open restored access");
    restored
        .check_integrity()
        .expect("restored access integrity");
    assert!(matches!(
        restored.authenticate_session(&grant_a.handle, None),
        Err(CandidateError::GrantChanged)
    ));
    let restored_error = query_candidate_rows(
        &restored,
        D08R_SOURCE_A,
        Some("session-1"),
        std::slice::from_ref(&owner_a1),
        false,
        64,
    )
    .expect_err("restored revoked owner query must fail");
    assert!(
        restored_error.contains("GrantChanged")
            || restored_error.contains("grant changed")
            || restored_error.contains("revoked"),
        "unexpected restored revoked query error: {restored_error}"
    );
    assert!(matches!(
        restored.exact_replay(&replay_handle_a1, source_key, "mixed-a-1", 0),
        Err(CandidateError::GrantChanged)
    ));
    let restored_compact_error = restored
        .compact_grant(&grant_a.handle, &[Some("session-2".to_owned())])
        .expect_err("restored revoked compaction must fail");
    assert!(
        restored_compact_error.contains("grant changed")
            || restored_compact_error.contains("revoked"),
        "unexpected restored revoked compaction error: {restored_compact_error}"
    );
    let restored_repersist_error = restored
        .persist_metadata_grant(&revoked_scope, 1, candidate_grant_nonce("d08r:d07:access"))
        .expect_err("restored revoked re-persist must fail closed");
    assert!(
        restored_repersist_error.contains("grant changed")
            || restored_repersist_error.contains("revoked"),
        "unexpected restored revoked re-persist error: {restored_repersist_error}"
    );
    restored
        .check_integrity()
        .expect("restored archive integrity after rejected re-persist");

    // Fresh grant B remains active across backup/restore and authorizes only
    // its own domain/session; old granted rows and archived block A stay
    // isolated to domain A.
    assert!(restored.authenticate_session(&grant_b.handle, None).is_ok());
    let restored_b = query_candidate_rows(
        &restored,
        D08R_SOURCE_A,
        Some("session-3"),
        std::slice::from_ref(&owner_b),
        false,
        64,
    )
    .expect("restored grant B archived read")
    .0;
    assert_eq!(restored_b.len(), 1);
    assert_eq!(restored_b[0].event_id, "fresh-b-1");
    assert_eq!(
        restored_b[0].identity.session_id.as_deref(),
        Some("session-3")
    );
    assert!(
        matches!(
            restored
                .exact_replay(&replay_handle_b, source_key, "fresh-b-1", 0)
                .expect("restored B replay"),
            Some(CandidateReplay::Archived { .. })
        ),
        "grant B archived replay must survive restore"
    );
    // A fresh active grant on the restored store with the same source and
    // revoked A's session must not see A's archived directory row or block:
    // directory filtering is by access domain, not merely source/session.
    let grant_c = persist_usage_grant(
        &mut restored,
        D08R_SOURCE_A,
        "d08r:d07:access-restored-c",
        &["session-1"],
    )
    .expect("fresh restored grant C");
    let domain_c = restored
        .access_domain_for(&grant_c.handle)
        .expect("restored domain C");
    assert_ne!(domain_a, domain_c);
    let owner_c = grant_c
        .owner(&restored, Some("session-1".into()))
        .expect("restored owner C");
    let handle_c = grant_c.session_handle(Some("session-1".to_owned()));
    let visible_to_c = query_candidate_rows(
        &restored,
        D08R_SOURCE_A,
        Some("session-1"),
        std::slice::from_ref(&owner_c),
        false,
        64,
    )
    .expect("fresh same-session C query")
    .0;
    assert!(
        visible_to_c.is_empty(),
        "fresh same-session grant must not see revoked A archived rows: {visible_to_c:?}"
    );
    assert!(
        restored
            .exact_replay(&handle_c, source_key, "mixed-a-1", 0)
            .expect("fresh same-session C replay")
            .is_none(),
        "fresh same-session grant must not replay revoked A block"
    );
    let archived_domain: String = restored
        .diagnostic_connection()
        .query_row(
            "SELECT access_domain FROM d14_directory
             WHERE source_key = ?1 AND session_id = 'session-1'",
            [source_key],
            |row| row.get(0),
        )
        .expect("revoked A directory row present");
    assert_eq!(archived_domain, domain_a);
    assert_ne!(archived_domain, domain_c);

    let after_restore = make_batch(
        D08R_SOURCE_A,
        Some("mixed-3"),
        "mixed-4",
        vec![usage_row(
            "fresh-b-2",
            0,
            "session-3",
            None,
            BASE_TIME_NS + 91_100,
            Some(11),
            Some(12),
        )],
    );
    admit_committed(&mut restored, &after_restore)
        .expect("admit fresh hot B evidence after restore");
    let rows_b = query_candidate_rows(
        &restored,
        D08R_SOURCE_A,
        Some("session-3"),
        &[owner_b],
        false,
        64,
    )
    .expect("fresh grant B mixed-tier read")
    .0;
    assert_eq!(rows_b.len(), 2, "archived B plus fresh hot B evidence");
    let event_ids: BTreeSet<&str> = rows_b.iter().map(|row| row.event_id.as_str()).collect();
    assert_eq!(event_ids, BTreeSet::from(["fresh-b-1", "fresh-b-2"]));
    assert!(
        rows_b
            .iter()
            .all(|row| row.identity.session_id.as_deref() == Some("session-3"))
    );

    let domains: Vec<String> = {
        let mut statement = restored
            .diagnostic_connection()
            .prepare("SELECT DISTINCT access_domain FROM d14_directory ORDER BY access_domain")
            .expect("prepare domains");
        statement
            .query_map([], |row| row.get(0))
            .expect("query domains")
            .collect::<std::result::Result<Vec<_>, _>>()
            .expect("collect domains")
    };
    assert!(domains.contains(&domain_a), "old archived domain retained");
    assert!(domains.contains(&domain_b), "fresh archived domain present");
    restored.check_integrity().expect("final access integrity");
}

#[test]
fn v2_d08r_d07_revoked_grant_conflict_and_cross_source_isolation() {
    let scratch = Scratch::new("d08r-d07-isolation");
    let db = scratch.root.join("isolation.sqlite");
    let mut archive = CandidateStore::create_fresh(&db).expect("create isolation candidate");

    // Owner A archives on source A, then is revoked. Its event key and digests
    // stay in the candidate external locator map so conflict detection remains
    // mandatory without decoding revoked content.
    let grant_a = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_A,
        "d08r:isolation:a",
        &["session-a"],
    )
    .expect("grant A");
    let domain_a = archive
        .access_domain_for(&grant_a.handle)
        .expect("domain A");
    let source_key_a = candidate_source_key(&archive, D08R_SOURCE_A).expect("source A key");
    let batch_a = make_batch(
        D08R_SOURCE_A,
        None,
        "a-1",
        vec![usage_row(
            "archived-a-1",
            0,
            "session-a",
            None,
            BASE_TIME_NS + 100_000,
            Some(424242),
            Some(434343),
        )],
    );
    admit_committed(&mut archive, &batch_a).expect("admit A");
    archive
        .compact_grant(&grant_a.handle, &[Some("session-a".to_owned())])
        .expect("compact A");
    let owner_a = grant_a
        .owner(&archive, Some("session-a".into()))
        .expect("owner A");
    let handle_a = grant_a.session_handle(Some("session-a".to_owned()));
    assert!(matches!(
        archive
            .exact_replay(&handle_a, source_key_a, "archived-a-1", 0)
            .expect("pre-revoke A replay"),
        Some(CandidateReplay::Archived { .. })
    ));

    // Owner B is an independent source B. Its handles and owner are captured
    // before A revocation, then it admits, compacts, reads, and replays after.
    let grant_b = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_B,
        "d08r:isolation:b",
        &["session-b"],
    )
    .expect("grant B");
    let source_key_b = candidate_source_key(&archive, D08R_SOURCE_B).expect("source B key");
    let domain_b = archive
        .access_domain_for(&grant_b.handle)
        .expect("domain B");
    let owner_b = grant_b
        .owner(&archive, Some("session-b".into()))
        .expect("owner B");
    let handle_b = grant_b.session_handle(Some("session-b".to_owned()));

    assert!(grant_a.revoke(&mut archive).expect("revoke A"));
    let denied_query = query_candidate_rows(
        &archive,
        D08R_SOURCE_A,
        Some("session-a"),
        std::slice::from_ref(&owner_a),
        false,
        64,
    )
    .expect_err("revoked A query must fail");
    assert!(
        denied_query.contains("GrantChanged")
            || denied_query.contains("grant changed")
            || denied_query.contains("revoked"),
        "unexpected revoked A query error: {denied_query}"
    );
    assert!(!denied_query.contains("424242") && !denied_query.contains("archived-a-1"));
    let denied_replay = archive
        .exact_replay(&handle_a, source_key_a, "archived-a-1", 0)
        .expect_err("revoked A replay must fail");
    assert!(matches!(denied_replay, CandidateError::GrantChanged));
    assert!(!denied_replay.to_string().contains("archived-a-1"));

    let batch_b = make_batch(
        D08R_SOURCE_B,
        None,
        "b-1",
        vec![usage_row(
            "archived-b-1",
            0,
            "session-b",
            None,
            BASE_TIME_NS + 100_100,
            Some(51),
            Some(52),
        )],
    );
    admit_committed(&mut archive, &batch_b).expect("admit B after A revocation");
    archive
        .compact_grant(&grant_b.handle, &[Some("session-b".to_owned())])
        .expect("compact B after A revocation");
    let rows_b = query_candidate_rows(
        &archive,
        D08R_SOURCE_B,
        Some("session-b"),
        std::slice::from_ref(&owner_b),
        false,
        64,
    )
    .expect("read B after A revocation")
    .0;
    assert_eq!(rows_b.len(), 1);
    assert_eq!(rows_b[0].event_id, "archived-b-1");
    match archive
        .exact_replay(&handle_b, source_key_b, "archived-b-1", 0)
        .expect("replay B after A revocation")
    {
        Some(CandidateReplay::Archived { observation, .. }) => {
            assert_eq!(observation.event_id, "archived-b-1");
        }
        other => panic!("unexpected B replay after A revocation: {other:?}"),
    }

    // Owner C on revoked A's source attempts to archive a conflicting record
    // with the same event key but different content. Conflict detection must
    // consult the external locator map, fail closed, and not reveal A's content.
    let grant_c = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_A,
        "d08r:isolation:c",
        &["session-c"],
    )
    .expect("grant C");
    let batch_c = make_batch(
        D08R_SOURCE_A,
        Some("a-1"),
        "a-2",
        vec![usage_row(
            "archived-a-1",
            0,
            "session-c",
            None,
            BASE_TIME_NS + 100_200,
            Some(777),
            Some(888),
        )],
    );
    admit_committed(&mut archive, &batch_c).expect("admit conflicting C row");
    let conflict_error = archive
        .compact_grant(&grant_c.handle, &[Some("session-c".to_owned())])
        .expect_err("conflicting archive after A revocation must fail");
    assert!(
        conflict_error.to_ascii_lowercase().contains("conflict"),
        "unexpected conflict error: {conflict_error}"
    );
    assert!(
        !conflict_error.contains("archived-a-1")
            && !conflict_error.contains("424242")
            && !conflict_error.contains("434343"),
        "conflict error must not reveal revoked content: {conflict_error}"
    );
    let journal_count: i64 = archive
        .diagnostic_connection()
        .query_row("SELECT COUNT(*) FROM d14_compaction_journal", [], |row| {
            row.get(0)
        })
        .expect("journal count");
    assert_eq!(
        journal_count, 0,
        "failed conflict compaction clears journal"
    );
    assert_eq!(
        candidate_counts(&archive).expect("counts"),
        (3, 1, 0, 2, 2),
        "A and B blocks remain, C conflicting hot row remains unarchived"
    );
    assert_ne!(domain_a, domain_b);
    archive
        .check_integrity()
        .expect("isolation final integrity");
}

#[test]
fn v2_d08r_d07_concurrent_revocation_compaction_recovery() {
    for point in ["compact-after-journal", "compact-after-blocks"] {
        let scratch = Scratch::new("d08r-d07-concurrent");
        let db = scratch.root.join("concurrent.sqlite");
        let marker = scratch.root.join("marker");
        let mut archive = CandidateStore::create_fresh(&db).expect("create concurrent candidate");
        let grant = persist_usage_grant(
            &mut archive,
            D08R_SOURCE_A,
            "d08r:fault:compact",
            &["session-fault"],
        )
        .expect("concurrent grant A");
        let domain_a = archive
            .access_domain_for(&grant.handle)
            .expect("concurrent domain A");
        let owner_a = grant
            .owner(&archive, Some("session-fault".into()))
            .expect("concurrent owner A");
        let handle_a = grant.session_handle(Some("session-fault".to_owned()));
        let batch = make_batch(D08R_SOURCE_A, None, "compact-cursor", fault_compact_rows());
        admit_committed(&mut archive, &batch).expect("admit concurrent rows");
        checkpoint_truncate(archive.diagnostic_connection(), "concurrent setup")
            .expect("concurrent checkpoint");
        drop(archive);

        // Pause a separate process after the journal (before blocks) or after
        // blocks commit (before recovery), then revoke A from another
        // connection before killing the writer.
        let mut child = spawn_fault_child_paused(point, "compact", &db, &marker)
            .expect("spawn concurrent compaction child");
        let revoke_connection =
            rusqlite::Connection::open(&db).expect("open raw revocation connection");
        revoke_connection
            .busy_timeout(Duration::from_secs(30))
            .expect("raw busy timeout");
        let updated = revoke_connection
            .execute(
                "UPDATE d10_grants SET enabled = 0 WHERE access_domain = ?1",
                [&domain_a],
            )
            .expect("revoke A concurrently");
        assert_eq!(updated, 1, "concurrent revocation must disable A");
        drop(revoke_connection);
        child.kill().expect("kill concurrent child");
        let status = child.wait().expect("wait concurrent child");
        assert_eq!(
            status.signal(),
            Some(9),
            "concurrent child must be SIGKILLed at {point}"
        );

        let mut reopened = CandidateStore::open_existing(&db).expect("reopen concurrent archive");
        reopened
            .check_integrity()
            .expect("concurrent recovery integrity");
        let expected_counts = if point == "compact-after-journal" {
            (1, 4, 0, 0, 0)
        } else {
            (1, 0, 0, 1, 1)
        };
        assert_eq!(
            candidate_counts(&reopened).expect("concurrent counts"),
            expected_counts,
            "unexpected recovered counts after concurrent revocation at {point}"
        );
        let journal_count: i64 = reopened
            .diagnostic_connection()
            .query_row("SELECT COUNT(*) FROM d14_compaction_journal", [], |row| {
                row.get(0)
            })
            .expect("concurrent journal count");
        assert_eq!(journal_count, 0);

        assert!(matches!(
            reopened.authenticate_session(&grant.handle, None),
            Err(CandidateError::GrantChanged)
        ));
        let query_error = query_candidate_rows(
            &reopened,
            D08R_SOURCE_A,
            Some("session-fault"),
            std::slice::from_ref(&owner_a),
            false,
            64,
        )
        .expect_err("revoked concurrent query must fail");
        assert!(query_error.contains("GrantChanged") || query_error.contains("revoked"));
        assert!(matches!(
            reopened.exact_replay(&handle_a, 1, "fault-compact-1", 0),
            Err(CandidateError::GrantChanged)
        ));
        assert!(
            reopened
                .compact_grant(&grant.handle, &[Some("session-fault".to_owned())])
                .expect_err("revoked concurrent compaction must fail")
                .contains("grant changed")
        );

        // An unrelated owner B still compacts after A's concurrent revocation
        // and recovery, without decoding A's revoked block.
        let grant_b = persist_usage_grant(
            &mut reopened,
            D08R_SOURCE_A,
            "d08r:d07:concurrent-b",
            &["session-b"],
        )
        .expect("concurrent grant B");
        let owner_b = grant_b
            .owner(&reopened, Some("session-b".into()))
            .expect("concurrent owner B");
        let handle_b = grant_b.session_handle(Some("session-b".to_owned()));
        let batch_b = make_batch(
            D08R_SOURCE_A,
            Some("compact-cursor"),
            "concurrent-b",
            vec![usage_row(
                "concurrent-b-1",
                0,
                "session-b",
                None,
                BASE_TIME_NS + 70_400,
                Some(21),
                Some(22),
            )],
        );
        admit_committed(&mut reopened, &batch_b).expect("admit concurrent B");
        reopened
            .compact_grant(&grant_b.handle, &[Some("session-b".to_owned())])
            .expect("compact concurrent B after A revocation");
        let rows_b = query_candidate_rows(
            &reopened,
            D08R_SOURCE_A,
            Some("session-b"),
            std::slice::from_ref(&owner_b),
            false,
            64,
        )
        .expect("read concurrent B")
        .0;
        assert_eq!(rows_b.len(), 1);
        assert_eq!(rows_b[0].event_id, "concurrent-b-1");
        assert!(matches!(
            reopened
                .exact_replay(&handle_b, 1, "concurrent-b-1", 0)
                .expect("replay concurrent B"),
            Some(CandidateReplay::Archived { .. })
        ));
        reopened
            .check_integrity()
            .expect("concurrent final integrity");
    }
}

#[test]
fn v2_d08r_d07_concurrent_revocation_before_write_transaction() {
    let scratch = Scratch::new("d08r-d07-write-race");
    let db = scratch.root.join("write-race.sqlite");
    let marker = scratch.root.join("marker");
    let mut archive = CandidateStore::create_fresh(&db).expect("create write race candidate");
    let grant = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_A,
        "d08r:fault:compact",
        &["session-fault"],
    )
    .expect("write race grant");
    let domain_a = archive
        .access_domain_for(&grant.handle)
        .expect("write race domain");
    let source_key = candidate_source_key(&archive, D08R_SOURCE_A).expect("write race source key");
    let owner_a = grant
        .owner(&archive, Some("session-fault".into()))
        .expect("write race owner");
    let handle_a = grant.session_handle(Some("session-fault".to_owned()));
    let batch = make_batch(D08R_SOURCE_A, None, "compact-cursor", fault_compact_rows());
    admit_committed(&mut archive, &batch).expect("admit write race rows");
    checkpoint_truncate(archive.diagnostic_connection(), "write race setup").expect("checkpoint");
    drop(archive);

    // Pause a separate writer after preflight authentication and journal
    // publication, immediately before the Immediate block-write transaction.
    // Revoke A from another connection, then release the writer: the in-tx
    // re-authentication must fail GrantChanged and commit nothing.
    let child = spawn_fault_child_paused(
        "compact-before-transaction",
        "compact-before-transaction",
        &db,
        &marker,
    )
    .expect("spawn write race child");
    let revoke_connection =
        rusqlite::Connection::open(&db).expect("open write race revocation connection");
    revoke_connection
        .busy_timeout(Duration::from_secs(30))
        .expect("write race busy timeout");
    let updated = revoke_connection
        .execute(
            "UPDATE d10_grants SET enabled = 0 WHERE access_domain = ?1",
            [&domain_a],
        )
        .expect("revoke A before block transaction");
    assert_eq!(updated, 1, "write race revocation must disable A");
    drop(revoke_connection);
    release_fault_child("compact-before-transaction", &marker).expect("release write race child");
    let status = wait_fault_child(child, "compact-before-transaction")
        .expect("wait released write race child");
    assert!(
        status.success(),
        "resumed writer must observe GrantChanged and exit cleanly: {status:?}"
    );

    let mut reopened = CandidateStore::open_existing(&db).expect("reopen write race archive");
    reopened.check_integrity().expect("write race integrity");
    assert_eq!(
        candidate_counts(&reopened).expect("write race counts"),
        (1, 4, 0, 0, 0),
        "revoked writer must commit zero blocks and retain all hot rows"
    );
    let journal_count: i64 = reopened
        .diagnostic_connection()
        .query_row("SELECT COUNT(*) FROM d14_compaction_journal", [], |row| {
            row.get(0)
        })
        .expect("write race journal count");
    assert_eq!(
        journal_count, 0,
        "revoked writer must not leave a journal row"
    );
    let enabled: i64 = reopened
        .diagnostic_connection()
        .query_row(
            "SELECT enabled FROM d10_grants WHERE access_domain = ?1",
            [&domain_a],
            |row| row.get(0),
        )
        .expect("write race revoked enabled flag");
    assert_eq!(enabled, 0);
    let denied = query_candidate_rows(
        &reopened,
        D08R_SOURCE_A,
        Some("session-fault"),
        std::slice::from_ref(&owner_a),
        false,
        64,
    )
    .expect_err("revoked owner after write race must fail");
    assert!(
        denied.contains("GrantChanged") || denied.contains("revoked"),
        "unexpected write race revoked error: {denied}"
    );
    assert!(matches!(
        reopened.exact_replay(&handle_a, source_key, "fault-compact-1", 0),
        Err(CandidateError::GrantChanged)
    ));
    assert!(
        reopened
            .compact_grant(&grant.handle, &[Some("session-fault".to_owned())])
            .expect_err("revoked compaction after write race must fail")
            .contains("grant changed")
    );
}

#[test]
fn v2_d08r_d07_locator_map_corruption_fails_closed() {
    let scratch = Scratch::new("d08r-d07-index-corrupt");
    let db = scratch.root.join("index-corrupt.sqlite");
    let mut archive = CandidateStore::create_fresh(&db).expect("create index-corrupt candidate");
    let grant_a = persist_usage_grant(&mut archive, D08R_SOURCE_A, "d08r:index:a", &["session-a"])
        .expect("index grant A");
    let source_key = candidate_source_key(&archive, D08R_SOURCE_A).expect("source key");
    let batch_a = make_batch(
        D08R_SOURCE_A,
        None,
        "index-a-1",
        vec![usage_row(
            "index-a-1",
            0,
            "session-a",
            None,
            BASE_TIME_NS + 110_000,
            Some(61),
            Some(62),
        )],
    );
    admit_committed(&mut archive, &batch_a).expect("admit index A");
    archive
        .compact_grant(&grant_a.handle, &[Some("session-a".to_owned())])
        .expect("compact index A");
    assert!(grant_a.revoke(&mut archive).expect("revoke index A"));

    let grant_b = persist_usage_grant(&mut archive, D08R_SOURCE_A, "d08r:index:b", &["session-b"])
        .expect("index grant B");
    let batch_b = make_batch(
        D08R_SOURCE_A,
        Some("index-a-1"),
        "index-b-1",
        vec![usage_row(
            "index-b-1",
            0,
            "session-b",
            None,
            BASE_TIME_NS + 110_100,
            Some(63),
            Some(64),
        )],
    );
    admit_committed(&mut archive, &batch_b).expect("admit index B");

    let deleted = archive
        .diagnostic_connection()
        .execute("DELETE FROM d14_locator_maps", [])
        .expect("delete locator map rows");
    assert_eq!(deleted, 1);
    let integrity_error = archive
        .check_integrity()
        .expect_err("missing locator map must fail integrity");
    assert!(
        integrity_error.to_string().contains("locator map"),
        "unexpected integrity error: {integrity_error}"
    );
    let compact_error = archive
        .compact_grant(&grant_b.handle, &[Some("session-b".to_owned())])
        .expect_err("incomplete locator map must fail closed");
    assert!(
        compact_error.contains("locator map"),
        "unexpected incomplete index error: {compact_error}"
    );
    assert!(!compact_error.contains("61") && !compact_error.contains("index-a-1"));
    let journal_count: i64 = archive
        .diagnostic_connection()
        .query_row("SELECT COUNT(*) FROM d14_compaction_journal", [], |row| {
            row.get(0)
        })
        .expect("journal count");
    assert_eq!(journal_count, 0);

    // If the map table is missing entirely, the external-locator arm must fail
    // closed without falling back to decoding revoked block A content.
    archive
        .diagnostic_connection()
        .execute("DROP TABLE d14_locator_maps", [])
        .expect("drop locator map table");
    let fallback_error = archive
        .compact_grant(&grant_b.handle, &[Some("session-b".to_owned())])
        .expect_err("missing locator map must not bypass revocation");
    assert!(
        fallback_error.contains("locator map table is missing"),
        "unexpected missing-map fallback error: {fallback_error}"
    );
    assert_eq!(
        candidate_counts(&archive).expect("counts after corruption"),
        (2, 1, 0, 1, 1)
    );
    let handle_b = grant_b.session_handle(Some("session-b".to_owned()));
    assert!(
        archive
            .exact_replay(&handle_b, source_key, "index-b-1", 0)
            .expect("hot B replay still authorized")
            .is_some()
    );
}

#[test]
fn v2_d08r_d07_locator_map_frame_tamper_fails_closed() {
    let scratch = Scratch::new("d08r-d07-map-tamper");
    let (db, _grant, _domain, _source_key) =
        setup_d07_archive(&scratch.root, "map-tamper").expect("setup locator map candidate");
    let connection = Connection::open(&db).expect("open locator map tamper case");
    let changed = connection
        .execute(
            "UPDATE d14_locator_maps SET map_digest = zeroblob(32)
             WHERE block_id = (SELECT MIN(block_id) FROM d14_locator_maps)",
            [],
        )
        .expect("tamper locator map digest");
    assert_eq!(changed, 1);
    drop(connection);
    let archive = CandidateStore::open_existing(&db).expect("reopen tampered locator map");
    let error = archive
        .check_integrity()
        .expect_err("tampered locator map must fail candidate integrity");
    assert!(
        error
            .to_string()
            .contains("locator map binding or digest mismatch"),
        "unexpected locator map tamper error: {error}"
    );
}

#[test]
fn v2_d08r_d07_locator_map_record_count_tamper_fails_closed() {
    let scratch = Scratch::new("d08r-d07-map-record-count-tamper");
    let (db, _grant, _domain, _source_key) =
        setup_d07_archive(&scratch.root, "map-record-count-tamper")
            .expect("setup locator map candidate");
    let connection = Connection::open(&db).expect("open locator map record-count tamper case");
    let changed = connection
        .execute(
            "UPDATE d14_locator_maps SET record_count = record_count + 1
             WHERE block_id = (SELECT MIN(block_id) FROM d14_locator_maps)",
            [],
        )
        .expect("tamper locator map record count");
    assert_eq!(changed, 1);
    drop(connection);
    let archive = CandidateStore::open_existing(&db).expect("reopen tampered locator map");
    let error = archive
        .check_integrity()
        .expect_err("locator map record count mismatch must fail candidate integrity");
    assert!(
        error
            .to_string()
            .contains("locator map row count differs from compact block header"),
        "unexpected locator map record-count tamper error: {error}"
    );
}

#[test]
fn v2_d08r_d07_mixed_candidate_backup_restore_table_parity() {
    let scratch = Scratch::new("d08r-d07-mixed");
    let (db, grant, _domain, _source_key) =
        setup_d07_archive(&scratch.root, "mixed").expect("setup mixed archive");
    let restored_db = scratch.root.join("mixed-restored.sqlite");
    let v1_path = scratch.root.join("mixed-v1.sqlite");
    let mut v1 = Store::open_fresh_with_page_size(&v1_path, 4096).expect("V1 mixed baseline");
    let batch1 = make_batch(
        D08R_SOURCE_A,
        None,
        "mixed-1",
        vec![
            usage_row(
                "mixed-a-1",
                0,
                "session-1",
                None,
                BASE_TIME_NS + 90_000,
                Some(1),
                Some(2),
            ),
            usage_row(
                "mixed-a-2",
                0,
                "session-1",
                None,
                BASE_TIME_NS + 90_100,
                Some(3),
                Some(4),
            ),
        ],
    );
    let batch2 = make_batch(
        D08R_SOURCE_A,
        Some("mixed-1"),
        "mixed-2",
        vec![
            usage_row(
                "mixed-b-1",
                0,
                "session-2",
                None,
                BASE_TIME_NS + 90_200,
                Some(5),
                Some(6),
            ),
            usage_row(
                "mixed-b-2",
                1,
                "session-2",
                None,
                BASE_TIME_NS + 90_300,
                Some(0),
                None,
            ),
        ],
    );
    v1.commit_batch(&batch1).expect("V1 admit batch1");
    v1.commit_batch(&batch2).expect("V1 admit batch2");

    let archive = CandidateStore::open_existing(&db).expect("open mixed archive");
    let owner_a1 = grant
        .owner(&archive, Some("session-1".into()))
        .expect("mixed owner 1");
    let owner_a2 = grant
        .owner(&archive, Some("session-2".into()))
        .expect("mixed owner 2");
    let owners = vec![owner_a1, owner_a2];
    let (source_rows, source_work) =
        query_candidate_rows(&archive, D08R_SOURCE_A, None, &owners, false, 64)
            .expect("source mixed query");
    assert_eq!(source_rows.len(), 4);
    assert!(
        source_work.block_reads >= 1,
        "mixed archive must read a block"
    );
    let v1_all = collect_v1(&v1, D08R_SOURCE_A, None, 2).expect("V1 mixed all query");
    assert_pages_equal("mixed source candidate vs V1", &v1_all, &source_rows)
        .expect("mixed source vs V1 parity");

    checkpoint_truncate(archive.diagnostic_connection(), "mixed backup").expect("checkpoint");
    assert_eq!(
        archive
            .fixture_cursor(D08R_SOURCE_A)
            .expect("source cursor"),
        Some("mixed-2".to_owned())
    );
    let source_tables = candidate_state(&archive).expect("source tables");
    drop(archive);
    d08::copy_sqlite_family(&db, &restored_db);
    d08::assert_quiescent_sqlite_copy(&restored_db);
    let restored = CandidateStore::open_existing(&restored_db).expect("open mixed restored");
    restored
        .check_integrity()
        .expect("mixed restored integrity");
    assert_eq!(
        candidate_state(&restored).expect("restored tables"),
        source_tables,
        "restored candidate table rows must match source row by row"
    );
    assert_eq!(
        restored
            .fixture_cursor(D08R_SOURCE_A)
            .expect("restored cursor"),
        Some("mixed-2".to_owned())
    );
    let owners_restored = vec![
        grant
            .owner(&restored, Some("session-1".into()))
            .expect("restored owner 1"),
        grant
            .owner(&restored, Some("session-2".into()))
            .expect("restored owner 2"),
    ];
    let (restored_rows, restored_work) =
        query_candidate_rows(&restored, D08R_SOURCE_A, None, &owners_restored, false, 64)
            .expect("restored mixed query");
    assert_pages_equal("mixed restored candidate vs V1", &v1_all, &restored_rows)
        .expect("mixed restored vs V1 parity");
    assert_pages_equal("mixed source vs restored", &source_rows, &restored_rows)
        .expect("mixed source vs restored parity");
    assert_eq!(source_work.block_reads, restored_work.block_reads);
    assert_eq!(source_work.decoded_records, restored_work.decoded_records);
    assert_eq!(source_work.decoded_bytes, restored_work.decoded_bytes);
}

fn copy_family(src: &Path, dst: &Path) -> Result<(), String> {
    d08::copy_sqlite_family(src, dst);
    d08::assert_quiescent_sqlite_copy(dst);
    Ok(())
}

fn query_corrupt_path(path: &Path, grant: &CandidateGrant, session: &str) -> Result<usize, String> {
    let archive = CandidateStore::open_existing(path)?;
    let owner = grant.owner(&archive, Some(session.to_owned()))?;
    let rows = run_query_against(&archive, D08R_SOURCE_A, Some(session), &[owner])?;
    Ok(rows.len())
}

#[test]
fn v2_d08r_d07_corrupt_candidate_rejects_backup_reads_and_restore() {
    let scratch = Scratch::new("d08r-d07-corrupt");
    let (db, grant, _domain, source_key) =
        setup_d07_archive(&scratch.root, "corrupt").expect("setup corrupt archive");
    let valid_backup = scratch.root.join("valid-backup.sqlite");
    candidate_backup_preflight(&db, &valid_backup).expect("valid backup preflight");
    assert!(valid_backup.exists());

    // 1. Block frame zeroed: D14 helper and direct read/integrity reject.
    let corrupt_block = scratch.root.join("corrupt-block.sqlite");
    assert!(
        corrupt_candidate_block_is_rejected(&db, &corrupt_block),
        "zeroed compact block must be rejected"
    );
    let corrupt_store = CandidateStore::open_existing(&corrupt_block).expect("open corrupt block");
    assert!(corrupt_store.check_integrity().is_err());
    let block_query_error = query_corrupt_path(&corrupt_block, &grant, "session-1")
        .expect_err("corrupt block read must fail");
    assert!(
        block_query_error.contains("corrupt") || block_query_error.contains("Corrupt"),
        "unexpected corrupt block read error: {block_query_error}"
    );
    let corrupt_backup_dest = scratch.root.join("corrupt-block-backup.sqlite");
    assert!(
        candidate_backup_preflight(&corrupt_block, &corrupt_backup_dest).is_err(),
        "corrupt block backup preflight must fail"
    );
    assert!(
        !corrupt_backup_dest.exists(),
        "failed backup must leave no destination"
    );

    // 2. Directory metadata tampered: integrity, read, and backup reject.
    let corrupt_dir = scratch.root.join("corrupt-dir.sqlite");
    copy_family(&db, &corrupt_dir).expect("copy dir corruption");
    {
        let connection = Connection::open(&corrupt_dir).expect("open dir corruption db");
        let changed = connection
            .execute(
                "UPDATE d14_directory SET record_count = record_count + 1
                 WHERE block_id = (SELECT MIN(block_id) FROM d14_directory)",
                [],
            )
            .expect("tamper directory record count");
        assert_eq!(changed, 1);
        checkpoint_truncate(&connection, "dir corruption").expect("checkpoint dir corruption");
    }
    let dir_store = CandidateStore::open_existing(&corrupt_dir).expect("open dir corrupt");
    let dir_integrity_error = dir_store
        .check_integrity()
        .expect_err("tampered directory must fail integrity");
    assert!(
        dir_integrity_error.contains("directory") || dir_integrity_error.contains("block"),
        "unexpected directory integrity error: {dir_integrity_error}"
    );
    let dir_query_error = query_corrupt_path(&corrupt_dir, &grant, "session-1")
        .expect_err("tampered directory read must fail");
    assert!(
        dir_query_error.contains("corrupt") || dir_query_error.contains("Corrupt"),
        "unexpected directory read error: {dir_query_error}"
    );
    let dir_backup_dest = scratch.root.join("corrupt-dir-backup.sqlite");
    assert!(candidate_backup_preflight(&corrupt_dir, &dir_backup_dest).is_err());
    assert!(!dir_backup_dest.exists());

    // 3. Hot payload tampered: integrity, hot read, exact replay, backup reject.
    let corrupt_hot = scratch.root.join("corrupt-hot.sqlite");
    copy_family(&db, &corrupt_hot).expect("copy hot corruption");
    {
        let connection = Connection::open(&corrupt_hot).expect("open hot corruption db");
        let changed = connection
            .execute(
                "UPDATE d14_hot_rows SET payload = CAST('{\"kind\":\"usage\"}' AS BLOB)
                 WHERE session_id = 'session-2' AND event_id = 'mixed-b-1'
                   AND revision = 0",
                [],
            )
            .expect("tamper hot payload");
        assert_eq!(changed, 1);
        checkpoint_truncate(&connection, "hot corruption").expect("checkpoint hot corruption");
    }
    let hot_store = CandidateStore::open_existing(&corrupt_hot).expect("open hot corrupt");
    let hot_integrity_error = hot_store
        .check_integrity()
        .expect_err("tampered hot payload must fail integrity");
    assert!(
        hot_integrity_error.contains("hot row payload digest mismatch"),
        "unexpected hot integrity error: {hot_integrity_error}"
    );
    let hot_query_error = query_corrupt_path(&corrupt_hot, &grant, "session-2")
        .expect_err("tampered hot read must fail");
    assert!(
        hot_query_error.contains("corrupt") || hot_query_error.contains("Corrupt"),
        "unexpected hot read error: {hot_query_error}"
    );
    let replay_handle_b = grant.session_handle(Some("session-2".to_owned()));
    assert!(
        matches!(
            hot_store.exact_replay(&replay_handle_b, source_key, "mixed-b-1", 0),
            Err(CandidateError::Corrupt(_))
        ),
        "tampered hot exact replay must return Corrupt"
    );
    let hot_backup_dest = scratch.root.join("corrupt-hot-backup.sqlite");
    assert!(candidate_backup_preflight(&corrupt_hot, &hot_backup_dest).is_err());
    assert!(!hot_backup_dest.exists());

    // 4. Missing directory row and revision index tamper: integrity and backup
    // preflight reject (open_existing alone does not certify integrity).
    let corrupt_missing_dir = scratch.root.join("missing-dir.sqlite");
    copy_family(&db, &corrupt_missing_dir).expect("copy missing dir");
    {
        let connection = Connection::open(&corrupt_missing_dir).expect("open missing dir db");
        connection
            .execute("DELETE FROM d14_directory", [])
            .expect("delete directory rows");
        checkpoint_truncate(&connection, "missing dir").expect("checkpoint missing dir");
    }
    let missing_store = CandidateStore::open_existing(&corrupt_missing_dir)
        .expect("missing directory opens before integrity check");
    assert!(
        missing_store
            .check_integrity()
            .expect_err("missing directory must fail integrity")
            .contains("missing directory"),
        "unexpected missing directory error"
    );
    let missing_backup_dest = scratch.root.join("missing-dir-backup.sqlite");
    assert!(candidate_backup_preflight(&corrupt_missing_dir, &missing_backup_dest).is_err());
    assert!(!missing_backup_dest.exists());

    let corrupt_revisions = scratch.root.join("corrupt-revisions.sqlite");
    copy_family(&db, &corrupt_revisions).expect("copy revision corruption");
    {
        let connection = Connection::open(&corrupt_revisions).expect("open revision db");
        let changed = connection
            .execute(
                "DELETE FROM d14_event_revisions WHERE event_id = 'mixed-b-2' AND revision = 1",
                [],
            )
            .expect("tamper revision index");
        assert_eq!(changed, 1);
        checkpoint_truncate(&connection, "revision corruption").expect("checkpoint revisions");
    }
    let revision_store = CandidateStore::open_existing(&corrupt_revisions)
        .expect("revision corruption opens before integrity check");
    assert!(
        revision_store
            .check_integrity()
            .expect_err("tampered revision index must fail integrity")
            .contains("revision index"),
        "unexpected revision integrity error"
    );
    let revision_backup_dest = scratch.root.join("corrupt-revisions-backup.sqlite");
    assert!(candidate_backup_preflight(&corrupt_revisions, &revision_backup_dest).is_err());
    assert!(!revision_backup_dest.exists());

    // An uncorrupted source still passes the same backup preflight after
    // all corruption cases, proving the rejection is tied to corruption.
    let valid_again = scratch.root.join("valid-backup-again.sqlite");
    candidate_backup_preflight(&db, &valid_again).expect("valid backup remains accepted");
}

// ---------------------------------------------------------------------------
// Strict runtime pager evidence on the candidate SHA
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PagerEnforcement {
    SampledSqliteProgress,
    ExactInEngineAcquisitionCap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProofVerdict {
    Pass,
    Blocked(&'static str),
}

impl ProofVerdict {
    fn is_pass(self) -> bool {
        matches!(self, Self::Pass)
    }
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "Pass",
            Self::Blocked(_) => "Blocked",
        }
    }
}

fn hard_pager_bound_verdict(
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

fn runtime_sql_accounting_closes(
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

#[derive(Debug, Clone, Copy)]
struct ExactRuntimeSqlAccounting {
    schema_prewarmed: bool,
    engine_fetch_attempts: u64,
    engine_page_grants: u64,
    engine_fetch_denials: u64,
    attached_page_grants: u64,
    attached_lookup_grants: u64,
    detached_grants: u64,
    caches_created: u64,
    caches_destroyed: u64,
    pager_acquisitions: u64,
    progress_callbacks: u64,
    completed_statements: u64,
    sqlite_vm_steps: u64,
    overshoot: u64,
    enforcement: PagerEnforcement,
}

fn exact_runtime_sql_accounting_verdict(accounting: ExactRuntimeSqlAccounting) -> ProofVerdict {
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

#[derive(Debug, Clone, Copy)]
enum DecodeMemoryApproval {
    Missing,
    Approved {
        max_peak_requested_bytes: u64,
        max_retained_requested_bytes: u64,
        max_stack_scratch_bytes: u64,
        max_process_peak_kib: u64,
    },
}

// Owner decision 2026-12-23 approves these inclusive initial ceilings for
// the isolated candidate-bound decoder probe only; they are not production
// safety bounds.
const OWNER_APPROVED_DECODE_MEMORY_APPROVAL: DecodeMemoryApproval =
    DecodeMemoryApproval::Approved {
        max_peak_requested_bytes: 1_048_576,
        max_retained_requested_bytes: 524_288,
        max_stack_scratch_bytes: 32_768,
        max_process_peak_kib: 65_536,
    };
const DECODE_MEMORY_APPROVAL: DecodeMemoryApproval = OWNER_APPROVED_DECODE_MEMORY_APPROVAL;

fn decode_memory_verdict(
    approval: DecodeMemoryApproval,
    measured_peak_requested_bytes: u64,
    measured_retained_requested_bytes: u64,
    stack_scratch_bytes: u64,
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
                && stack_scratch_bytes <= max_stack_scratch_bytes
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

fn pager_budgets(pager_limit: u64) -> RangeReadBudgets {
    let mut budgets = RangeReadBudgets::sparse();
    budgets.max_candidate_keys = 4096;
    budgets.max_directory_entries = 1024;
    budgets.max_decoded_records = 512;
    budgets.max_decoded_bytes = 4 * 1024 * 1024;
    budgets.max_block_reads = 32;
    budgets.max_latest_revision_rows = 16;
    budgets.max_locator_work_units = 1_000_000;
    budgets.max_vm_steps = 100_000_000;
    budgets.max_pager_page_acquisitions = pager_limit;
    budgets
}

struct PagerRun {
    outcome: Result<RangeHistoryResult, D11Error>,
    pager: agenturm_sqlite_metrics::PagerPageAcquisitions,
    engine: pcache::CapSnapshot,
}

fn strict_pager_runtime_status(
    baseline_exact: bool,
    exact_hard: bool,
    exact_runtime: bool,
    fresh_unpreamed: bool,
    sampled_hard: bool,
    sampled_runtime: bool,
) -> &'static str {
    let positive_proof = baseline_exact && exact_hard && exact_runtime;
    let negative_controls = !fresh_unpreamed && !sampled_hard && !sampled_runtime;
    if positive_proof && negative_controls {
        "PASS"
    } else {
        "BLOCKED"
    }
}

fn run_candidate_pager_read(
    path: &Path,
    grant: &GrantHandle,
    prewarm_schema: bool,
    cap: u64,
    pager_limit: u64,
) -> Result<PagerRun, String> {
    pcache::reset(u64::MAX);
    let setup = CandidateStore::open_existing(path)?;
    let mut owners = Vec::new();
    for session in ["session-pager-0", "session-pager-1"] {
        owners.push(
            setup
                .authenticate_session(grant, Some(session.to_owned()))
                .map_err(|e| format!("pager owner {session}: {e}"))?
                .owner,
        );
    }
    let snapshot = setup.snapshot().map_err(|e| e.to_string())?;
    drop(setup);

    pcache::reset(u64::MAX);
    let connection =
        Connection::open(path).map_err(|e| format!("open pager measurement connection: {e}"))?;
    if prewarm_schema {
        let tables: i64 = connection
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .map_err(|e| format!("prewarm schema: {e}"))?;
        assert!(tables > 0, "schema prewarm must load candidate schema");
        let _: (i64, i64) = connection
            .query_row(
                "SELECT history_watermark, hot_row_count FROM d14_meta WHERE singleton = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| format!("prewarm meta: {e}"))?;
    }
    let transaction = connection
        .unchecked_transaction()
        .map_err(|e| format!("begin pager tx: {e}"))?;
    let outer_pager =
        PagerPageScope::start(&connection).map_err(|e| format!("start outer pager: {e}"))?;
    pcache::reset(cap);
    let query = RangeHistoryQuery {
        limit: 64,
        snapshot_id: Some(snapshot.snapshot_id),
        source_id: Some(D08R_SOURCE_A),
        session_id: None,
        turn_id: None,
        worker_filter: None,
        before: None,
        authorized_owners: &owners,
        latest_revision_only: false,
        budgets: pager_budgets(pager_limit),
    };
    let outcome = query_candidate(&transaction, &query, snapshot, |_| true);
    let engine = pcache::snapshot();
    let pager = outer_pager
        .snapshot()
        .map_err(|e| format!("snapshot outer pager: {e}"))?;
    let _ = transaction.rollback();
    Ok(PagerRun {
        outcome,
        pager,
        engine,
    })
}

fn pager_exact_accounting(
    prewarmed: bool,
    pager: agenturm_sqlite_metrics::PagerPageAcquisitions,
    engine: pcache::CapSnapshot,
    result: &RangeHistoryResult,
) -> ExactRuntimeSqlAccounting {
    ExactRuntimeSqlAccounting {
        schema_prewarmed: prewarmed,
        engine_fetch_attempts: engine.attempts,
        engine_page_grants: engine.granted,
        engine_fetch_denials: engine.denied,
        attached_page_grants: engine.attached_page_grants,
        attached_lookup_grants: engine.attached_lookup_grants,
        detached_grants: engine.detached_grants,
        caches_created: engine.caches_created,
        caches_destroyed: engine.caches_destroyed,
        pager_acquisitions: pager.page_acquisitions(),
        progress_callbacks: result.work.progress_callbacks,
        completed_statements: result.work.completed_sql_statements,
        sqlite_vm_steps: result.work.sqlite_vm_steps,
        overshoot: result.work.pager_page_acquisition_overshoot,
        enforcement: PagerEnforcement::ExactInEngineAcquisitionCap,
    }
}

fn seed_pager_candidate(path: &Path) -> Result<GrantHandle, String> {
    let mut archive = CandidateStore::create_fresh(path)?;
    let grant = persist_usage_grant(
        &mut archive,
        D08R_SOURCE_A,
        "d08r:pager:strict",
        &["session-pager-0", "session-pager-1"],
    )?;
    let rows = vec![
        usage_row(
            "pager-p0-1",
            0,
            "session-pager-0",
            None,
            BASE_TIME_NS + 100_000,
            Some(1),
            Some(2),
        ),
        usage_row(
            "pager-p0-2",
            0,
            "session-pager-0",
            None,
            BASE_TIME_NS + 100_100,
            Some(3),
            Some(4),
        ),
        usage_row(
            "pager-p0-3",
            0,
            "session-pager-0",
            None,
            BASE_TIME_NS + 100_200,
            Some(5),
            Some(6),
        ),
        usage_row(
            "pager-p0-4",
            0,
            "session-pager-0",
            None,
            BASE_TIME_NS + 100_300,
            Some(7),
            Some(8),
        ),
        usage_row(
            "pager-p1-1",
            0,
            "session-pager-1",
            None,
            BASE_TIME_NS + 100_400,
            Some(9),
            Some(10),
        ),
        usage_row(
            "pager-p1-2",
            0,
            "session-pager-1",
            None,
            BASE_TIME_NS + 100_500,
            Some(11),
            Some(12),
        ),
        usage_row(
            "pager-p1-3",
            0,
            "session-pager-1",
            None,
            BASE_TIME_NS + 100_600,
            Some(13),
            Some(14),
        ),
        usage_row(
            "pager-p1-4",
            0,
            "session-pager-1",
            None,
            BASE_TIME_NS + 100_700,
            Some(15),
            Some(16),
        ),
    ];
    let batch = make_batch(D08R_SOURCE_A, None, "pager-1", rows);
    admit_committed(&mut archive, &batch)?;
    archive.compact_grant(&grant.handle, &[Some("session-pager-0".to_owned())])?;
    checkpoint_truncate(archive.diagnostic_connection(), "pager seed")?;
    archive.check_integrity()?;
    Ok(grant.handle)
}

#[test]
fn v2_d08r_range_decode_preflight_resumes_without_overshoot() {
    let scratch = Scratch::new("d08r-range-preflight");
    let path = scratch.root.join("candidate.sqlite");
    let mut store = CandidateStore::create_fresh(&path).unwrap();
    let session = "session-decode-budget";
    let grant = persist_usage_grant(
        &mut store,
        D08R_SOURCE_A,
        "d08r:decode:preflight",
        &[session],
    )
    .unwrap();
    for (previous, cursor, event, offset) in [
        (None, "first", "decode-budget-old", 1),
        (Some("first"), "second", "decode-budget-new", 2),
    ] {
        let batch = make_batch(
            D08R_SOURCE_A,
            previous,
            cursor,
            vec![usage_row(
                event,
                0,
                session,
                None,
                BASE_TIME_NS + offset,
                Some(1),
                Some(2),
            )],
        );
        admit_committed(&mut store, &batch).unwrap();
        store
            .compact_grant(&grant.handle, &[Some(session.to_owned())])
            .unwrap();
    }
    let auth = store
        .authenticate_session(&grant.handle, Some(session.to_owned()))
        .unwrap();
    let connection = store.diagnostic_connection();
    let blocks: Vec<(i64, usize, usize)> = connection.prepare(
        "SELECT block_id, uncompressed_len, record_count FROM d10_compact_blocks ORDER BY last_observed_at_unix_ns DESC",
    ).unwrap().query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert_eq!(blocks.len(), 2);
    let (newest_id, newest_bytes, newest_records) = blocks[0];
    let scoped_grant = grant.session_handle(Some(session.to_owned()));
    assert!(matches!(
        archive_lab::read_compact_block_with_decode_budget(
            connection,
            &scoped_grant,
            newest_id,
            newest_bytes - 1,
            newest_records
        ),
        Err(D10Error::DecodeBudgetExceeded)
    ));
    assert!(matches!(
        archive_lab::read_compact_block_with_decode_budget(
            connection,
            &scoped_grant,
            newest_id,
            newest_bytes,
            newest_records - 1
        ),
        Err(D10Error::DecodeBudgetExceeded)
    ));
    let mut budgets = RangeReadBudgets::sparse();
    budgets.max_decoded_bytes = newest_bytes;
    let snapshot = store.snapshot().unwrap();
    let owners = [auth.owner];
    let query = RangeHistoryQuery {
        limit: 64,
        snapshot_id: Some(snapshot.snapshot_id),
        source_id: Some(D08R_SOURCE_A),
        session_id: Some(session),
        turn_id: None,
        worker_filter: None,
        before: None,
        authorized_owners: &owners,
        latest_revision_only: false,
        budgets,
    };
    let first = store
        .query_candidate_in(&query, snapshot.clone(), |_| true)
        .unwrap();
    assert_eq!(first.work.decoded_bytes, newest_bytes);
    assert_eq!(first.work.block_reads, 1);
    assert_eq!(first.page.observations.len(), 1);
    assert_eq!(first.page.observations[0].event_id, "decode-budget-new");
    let RangeCoverage::Incomplete {
        before: Some(before),
        ..
    } = first.coverage
    else {
        panic!("expected a resumable partial page")
    };
    let mut next = query;
    next.before = Some(&before);
    next.budgets.max_decoded_bytes = blocks[1].1;
    let second = store.query_candidate_in(&next, snapshot, |_| true).unwrap();
    assert!(matches!(second.coverage, RangeCoverage::Complete));
    assert_eq!(second.page.observations.len(), 1);
    assert_eq!(second.page.observations[0].event_id, "decode-budget-old");
    assert_eq!(second.work.decoded_bytes, blocks[1].1);

    connection
        .execute(
            "UPDATE d10_compact_blocks SET uncompressed_len = 1 WHERE block_id = ?1",
            [newest_id],
        )
        .unwrap();
    assert!(matches!(
        archive_lab::read_compact_block_with_decode_budget(
            connection,
            &scoped_grant,
            newest_id,
            1,
            newest_records
        ),
        Err(D10Error::Corrupt(
            "SQLite decode bounds differ from verified frame"
        ))
    ));
}

#[test]
#[ignore]
fn v2_d08r_strict_pager_child_probe() {
    if env::var_os(PAGER_CHILD_ENV).is_none() {
        return;
    }
    pcache::install();
    let scratch = Scratch::new("d08r-pager-child");
    let path = scratch.root.join("pager.sqlite");
    let grant = seed_pager_candidate(&path).expect("seed pager candidate");

    let baseline_run = run_candidate_pager_read(&path, &grant, true, u64::MAX, 10_000_000)
        .expect("baseline pager run");
    let baseline = match &baseline_run.outcome {
        Ok(result) => {
            assert!(
                matches!(result.coverage, RangeCoverage::Complete),
                "baseline candidate read must be Complete"
            );
            assert_eq!(result.page.observations.len(), 8);
            result
        }
        Err(error) => panic!("baseline candidate read failed: {error:?}"),
    };
    let baseline_engine = baseline_run.engine;
    let baseline_pager = baseline_run.pager.page_acquisitions();
    assert!(baseline_pager > 0, "baseline must acquire SQLite pages");
    assert_eq!(baseline_engine.denied, 0);
    assert_eq!(
        baseline_engine.granted,
        baseline_engine.attached_page_grants
            + baseline_engine.attached_lookup_grants
            + baseline_engine.detached_grants
    );
    assert_eq!(baseline_engine.attempts, baseline_engine.granted);
    assert_eq!(
        baseline_engine.caches_created, baseline_engine.caches_destroyed,
        "transient candidate caches must close"
    );
    let baseline_accounting =
        pager_exact_accounting(true, baseline_run.pager, baseline_engine, baseline);
    let baseline_exact_verdict = exact_runtime_sql_accounting_verdict(baseline_accounting);

    let exact_cap = baseline_engine.granted;
    let exact_run = run_candidate_pager_read(&path, &grant, true, exact_cap, 10_000_000)
        .expect("exact cap run");
    let exact_result = match &exact_run.outcome {
        Ok(result) => {
            assert!(matches!(result.coverage, RangeCoverage::Complete));
            assert_eq!(result.page.observations.len(), 8);
            result
        }
        Err(error) => panic!("exact cap run failed: {error:?}"),
    };
    assert_eq!(exact_run.engine.granted, exact_cap);
    assert_eq!(exact_run.engine.denied, 0);
    assert_eq!(exact_run.engine.attempts, exact_cap);
    assert_eq!(exact_run.pager.page_acquisitions(), baseline_pager);
    let exact_accounting =
        pager_exact_accounting(true, exact_run.pager, exact_run.engine, exact_result);
    let exact_verdict = exact_runtime_sql_accounting_verdict(exact_accounting);
    let exact_hard_verdict = hard_pager_bound_verdict(
        PagerEnforcement::ExactInEngineAcquisitionCap,
        exact_cap,
        exact_run.engine.granted,
        exact_result.work.pager_page_acquisition_overshoot,
    );

    let under_cap = baseline_engine.granted - 1;
    let under_run = run_candidate_pager_read(&path, &grant, true, under_cap, 10_000_000)
        .expect("under cap run");
    assert!(
        under_run.outcome.is_err(),
        "cap one below baseline must fail closed"
    );
    assert!(under_run.engine.denied > 0);
    assert!(under_run.engine.granted <= under_cap);
    assert_eq!(
        under_run.engine.attempts,
        under_run.engine.granted + under_run.engine.denied
    );
    assert!(under_run.pager.page_acquisitions() <= under_cap);

    let tiny_cap = 1;
    let tiny_run =
        run_candidate_pager_read(&path, &grant, true, tiny_cap, 10_000_000).expect("tiny cap run");
    assert!(tiny_run.outcome.is_err());
    assert_eq!(tiny_run.engine.granted, tiny_cap);
    assert!(tiny_run.engine.denied > 0);
    assert!(tiny_run.pager.page_acquisitions() <= tiny_cap);

    let fresh_run = run_candidate_pager_read(&path, &grant, false, u64::MAX, 10_000_000)
        .expect("fresh unpreamed run");
    let fresh_result = match &fresh_run.outcome {
        Ok(result) => result,
        Err(error) => panic!("fresh unpreamed candidate read failed: {error:?}"),
    };
    let fresh_accounting =
        pager_exact_accounting(false, fresh_run.pager, fresh_run.engine, fresh_result);
    let fresh_verdict = exact_runtime_sql_accounting_verdict(fresh_accounting);
    assert!(
        fresh_run.pager.page_acquisitions() > baseline_pager,
        "fresh unpreamed run must acquire schema pages absent from the prewarmed baseline: {}",
        fresh_run.pager.page_acquisitions()
    );
    assert!(
        fresh_run.engine.granted > baseline_engine.granted,
        "fresh unpreamed run must grant more engine fetches than baseline: {}",
        fresh_run.engine.granted
    );
    assert_eq!(
        fresh_result.work.completed_sql_statements, baseline.work.completed_sql_statements,
        "schema loading must not change traced completed statements"
    );
    assert_eq!(
        fresh_result.work.sqlite_vm_steps, baseline.work.sqlite_vm_steps,
        "schema loading must not change traced VM steps"
    );
    assert!(
        fresh_run.pager.page_acquisitions() == fresh_run.engine.attached_page_grants,
        "fresh run DBSTATUS pager acquisitions ({}) must equal PCache attached grants ({})",
        fresh_run.pager.page_acquisitions(),
        fresh_run.engine.attached_page_grants
    );
    assert!(
        !fresh_verdict.is_pass(),
        "fresh unpreamed candidate accounting must remain BLOCKED"
    );

    let sampled_run =
        run_candidate_pager_read(&path, &grant, true, u64::MAX, 1).expect("sampled budget run");
    let (
        sampled_outcome,
        sampled_pager,
        sampled_overshoot,
        sampled_statements,
        sampled_vm_steps,
        sampled_callbacks,
    ) = match &sampled_run.outcome {
        Err(D11Error::UnsafeResume(message)) => {
            assert_eq!(
                *message, "candidate bounded read stopped before advancing a cursor",
                "sampled budget 1 without an advanced cursor must fail closed"
            );
            let pager = sampled_run.pager.page_acquisitions();
            ("unsafe_resume", pager, pager.saturating_sub(1), 0, 0, 0)
        }
        Ok(result) => {
            assert!(
                matches!(
                    result.coverage,
                    RangeCoverage::Incomplete {
                        before: Some(_),
                        ..
                    }
                ),
                "sampled pager budget may only return Incomplete with an advanced cursor"
            );
            assert!(
                result.work.pager_page_acquisitions > 1,
                "sampled pager accounting must overshoot budget 1"
            );
            assert!(result.work.pager_page_acquisition_overshoot >= 1);
            (
                "incomplete",
                result.work.pager_page_acquisitions,
                result.work.pager_page_acquisition_overshoot,
                result.work.completed_sql_statements,
                result.work.sqlite_vm_steps,
                result.work.progress_callbacks,
            )
        }
        Err(error) => {
            panic!("sampled pager budget must fail closed with UnsafeResume: {error:?}")
        }
    };
    assert!(
        sampled_pager > 1,
        "sampled pager budget must acquire beyond budget 1: {sampled_pager}"
    );
    assert!(
        sampled_overshoot >= 1,
        "sampled pager accounting must report overshoot beyond budget 1: {sampled_overshoot}"
    );
    let sampled_hard_verdict = hard_pager_bound_verdict(
        PagerEnforcement::SampledSqliteProgress,
        1,
        sampled_pager,
        sampled_overshoot,
    );
    let sampled_runtime_verdict = runtime_sql_accounting_closes(
        sampled_pager,
        sampled_callbacks,
        sampled_statements,
        sampled_vm_steps,
        sampled_overshoot,
        PagerEnforcement::SampledSqliteProgress,
    );
    assert!(!sampled_hard_verdict.is_pass());
    assert!(!sampled_runtime_verdict.is_pass());
    assert!(
        baseline_exact_verdict.is_pass(),
        "baseline exact runtime accounting must close: {baseline_exact_verdict:?}"
    );
    assert!(
        exact_hard_verdict.is_pass(),
        "exact PCache cap mechanism must close at the measured grant count"
    );
    assert!(
        exact_verdict.is_pass(),
        "exact runtime accounting must close: {exact_verdict:?}"
    );
    let strict_pager_runtime_bound_status = strict_pager_runtime_status(
        baseline_exact_verdict.is_pass(),
        exact_hard_verdict.is_pass(),
        exact_verdict.is_pass(),
        fresh_verdict.is_pass(),
        sampled_hard_verdict.is_pass(),
        sampled_runtime_verdict.is_pass(),
    );
    assert_eq!(
        strict_pager_runtime_bound_status, "PASS",
        "strict pager runtime bound must close with both negative controls blocked"
    );

    println!(
        "{PAGER_EVIDENCE_MARKER}strict_pager_runtime_bound_status={strict_pager_runtime_bound_status} baseline_pager={baseline_pager} baseline_engine_grants={} attached_grants={} attached_lookup_grants={} detached_grants={} detached_caches={} baseline_work_pager={} baseline_statements={} baseline_vm_steps={} baseline_callbacks={} baseline_overshoot={} baseline_exact_verdict={} exact_cap={exact_cap} exact_cap_completed=1 exact_denied={} exact_pager={} exact_work_pager={} exact_work_statements={} exact_work_vm_steps={} exact_work_callbacks={} exact_work_overshoot={} exact_hard_bound_verdict={} exact_runtime_verdict={} under_cap_granted={} under_cap_denied={} under_cap_pager={} tiny_cap_granted={} tiny_cap_denied={} tiny_cap_pager={} fresh_pager={} fresh_engine_grants={} fresh_exact_verdict={} sampled_outcome={} sampled_pager={} sampled_engine_grants={} sampled_overshoot={} sampled_hard_verdict={} sampled_runtime_verdict={}",
        baseline_engine.granted,
        baseline_engine.attached_page_grants,
        baseline_engine.attached_lookup_grants,
        baseline_engine.detached_grants,
        baseline_engine.caches_created,
        baseline.work.pager_page_acquisitions,
        baseline.work.completed_sql_statements,
        baseline.work.sqlite_vm_steps,
        baseline.work.progress_callbacks,
        baseline.work.pager_page_acquisition_overshoot,
        baseline_exact_verdict.label(),
        exact_run.engine.denied,
        exact_run.pager.page_acquisitions(),
        exact_result.work.pager_page_acquisitions,
        exact_result.work.completed_sql_statements,
        exact_result.work.sqlite_vm_steps,
        exact_result.work.progress_callbacks,
        exact_result.work.pager_page_acquisition_overshoot,
        exact_hard_verdict.label(),
        exact_verdict.label(),
        under_run.engine.granted,
        under_run.engine.denied,
        under_run.pager.page_acquisitions(),
        tiny_run.engine.granted,
        tiny_run.engine.denied,
        tiny_run.pager.page_acquisitions(),
        fresh_run.pager.page_acquisitions(),
        fresh_run.engine.granted,
        fresh_verdict.label(),
        sampled_outcome,
        sampled_pager,
        sampled_run.engine.granted,
        sampled_overshoot,
        sampled_hard_verdict.label(),
        sampled_runtime_verdict.label(),
    );
}

#[test]
fn v2_d08r_strict_pager_runtime_proof_on_candidate() {
    let executable = std::env::current_exe().expect("current test executable");
    let output = Command::new(executable)
        .args([
            "--ignored",
            PAGER_CHILD_FILTER,
            "--nocapture",
            "--test-threads=1",
        ])
        .env(PAGER_CHILD_ENV, "1")
        .output()
        .expect("run isolated candidate pager child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "candidate pager child failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let evidence = stdout
        .lines()
        .find_map(|line| line.find(PAGER_EVIDENCE_MARKER).map(|index| &line[index..]))
        .unwrap_or_else(|| panic!("missing {PAGER_EVIDENCE_MARKER} in child output:\n{stdout}"));
    let fields: BTreeMap<&str, &str> = evidence[PAGER_EVIDENCE_MARKER.len()..]
        .split_whitespace()
        .filter_map(|part| part.split_once('='))
        .collect();
    let expected_verdicts = [
        ("baseline_exact_verdict", "Pass"),
        ("exact_hard_bound_verdict", "Pass"),
        ("exact_runtime_verdict", "Pass"),
        ("fresh_exact_verdict", "Blocked"),
        ("sampled_hard_verdict", "Blocked"),
        ("sampled_runtime_verdict", "Blocked"),
    ];
    for (key, expected) in expected_verdicts {
        let actual = fields
            .get(key)
            .copied()
            .unwrap_or_else(|| panic!("missing {key} in child evidence: {evidence}"));
        assert_eq!(actual, expected, "unexpected {key}: {evidence}");
    }
    let computed_status = strict_pager_runtime_status(
        fields.get("baseline_exact_verdict").copied() == Some("Pass"),
        fields.get("exact_hard_bound_verdict").copied() == Some("Pass"),
        fields.get("exact_runtime_verdict").copied() == Some("Pass"),
        fields.get("fresh_exact_verdict").copied() == Some("Pass"),
        fields.get("sampled_hard_verdict").copied() == Some("Pass"),
        fields.get("sampled_runtime_verdict").copied() == Some("Pass"),
    );
    assert_eq!(
        fields.get("strict_pager_runtime_bound_status").copied(),
        Some(computed_status),
        "printed status must equal the status computed from verdicts: {evidence}"
    );
    assert_eq!(
        computed_status, "PASS",
        "strict pager runtime bound must close with both negative controls blocked: {evidence}"
    );
    println!("{evidence}");
}

#[test]
fn v2_d08r_empty_owner_pager_accounting_fails_closed() {
    let scratch = Scratch::new("d08r-empty-owner");
    let path = scratch.root.join("pager.sqlite");
    let _grant = seed_pager_candidate(&path).expect("seed pager candidate");
    let archive = CandidateStore::open_existing(&path).expect("open pager candidate");
    let snapshot = archive.snapshot().expect("pager snapshot");
    let complete_query = RangeHistoryQuery {
        limit: 64,
        snapshot_id: Some(snapshot.snapshot_id),
        source_id: Some(D08R_SOURCE_A),
        session_id: None,
        turn_id: None,
        worker_filter: None,
        before: None,
        authorized_owners: &[],
        latest_revision_only: false,
        budgets: pager_budgets(10_000_000),
    };
    let complete = archive
        .query_candidate_in(&complete_query, snapshot.clone(), |_| true)
        .expect("empty-owner query");
    assert!(matches!(complete.coverage, RangeCoverage::Complete));
    assert!(complete.page.observations.is_empty());
    assert!(
        complete.work.pager_page_acquisitions > 0
            && complete.work.completed_sql_statements > 0
            && complete.work.sqlite_vm_steps > 0
            && complete.work.progress_callbacks > 0,
        "empty-owner read must report measured SQL/pager work, got {:?}",
        complete.work
    );
    assert_eq!(complete.work.pager_page_acquisition_overshoot, 0);

    let tight_query = RangeHistoryQuery {
        budgets: pager_budgets(1),
        ..complete_query
    };
    let error = archive
        .query_candidate_in(&tight_query, snapshot, |_| true)
        .expect_err("empty-owner overshoot must fail closed instead of Complete");
    assert!(
        matches!(error, D11Error::UnsafeResume(_)),
        "empty-owner overshoot must fail closed with UnsafeResume, got {error:?}"
    );
}

// ---------------------------------------------------------------------------
// Strict decode-memory evidence on the candidate SHA
// ---------------------------------------------------------------------------

fn decode_random_text(index: usize, salt: u64, len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut state = (index as u64 + 1)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(salt.wrapping_mul(0xD1B5_4A32_D192_ED03));
    let mut text = String::with_capacity(len);
    for _ in 0..len {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^= mixed >> 31;
        text.push(ALPHABET[(mixed % ALPHABET.len() as u64) as usize] as char);
    }
    text
}

#[derive(Debug, Clone, Copy, Default)]
struct DecodeRowPad {
    identity_extra: usize,
    event_extra: usize,
}

fn decode_identity_text(index: usize, salt: u64, len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    assert!(len >= DECODE_MIN_IDENTITY_FIELD_BYTES);
    let mut text = String::with_capacity(len);
    text.push(ALPHABET[index % ALPHABET.len()] as char);
    text.push(ALPHABET[(index / ALPHABET.len()) % ALPHABET.len()] as char);
    text.push_str(&decode_random_text(index, salt, len - 2));
    text
}

fn decode_tool_row(index: usize, pad: DecodeRowPad) -> StoredObservation {
    let prefix = format!("decode-event-{index:03}-");
    let event_capacity = DECODE_EVENT_ID_MAX_BYTES - prefix.len();
    let identity_capacity =
        3 * (DECODE_IDENTIFIER_FIELD_MAX_BYTES - DECODE_MIN_IDENTITY_FIELD_BYTES);
    assert!(pad.identity_extra <= identity_capacity);
    assert!(pad.event_extra < event_capacity);
    let mut remaining = pad.identity_extra;
    let mut take = |max: usize| {
        let extra = remaining.min(max - DECODE_MIN_IDENTITY_FIELD_BYTES);
        remaining -= extra;
        DECODE_MIN_IDENTITY_FIELD_BYTES + extra
    };
    let worker_len = take(DECODE_IDENTIFIER_FIELD_MAX_BYTES);
    let turn_len = take(DECODE_IDENTIFIER_FIELD_MAX_BYTES);
    let operation_len = take(DECODE_IDENTIFIER_FIELD_MAX_BYTES);
    assert_eq!(remaining, 0);
    let event_id = format!(
        "{prefix}{}",
        decode_random_text(index, 4, 1 + pad.event_extra)
    );
    let mut row = tool_row(
        &event_id,
        0,
        DECODE_SESSION,
        BASE_TIME_NS + 110_000 + index as u64,
        "succeeded",
    );
    row.identity.worker_id = Some(decode_identity_text(index, 1, worker_len));
    row.identity.turn_id = Some(decode_identity_text(index, 2, turn_len));
    row.identity.operation_id = Some(decode_identity_text(index, 3, operation_len));
    row
}

fn seed_decode_candidate_rows(
    path: &Path,
    pads: &[DecodeRowPad],
) -> Result<(GrantHandle, String), String> {
    assert_eq!(pads.len(), MAX_BLOCK_RECORDS);
    let mut archive = CandidateStore::create_fresh(path)?;
    let grant = persist_tool_grant(
        &mut archive,
        D08R_SOURCE_A,
        "d08r:decode-memory",
        &[DECODE_SESSION],
    )?;
    let rows: Vec<StoredObservation> = pads
        .iter()
        .enumerate()
        .map(|(index, &pad)| decode_tool_row(index, pad))
        .collect();
    let batch = make_batch(D08R_SOURCE_A, None, "decode-1", rows);
    admit_committed(&mut archive, &batch)?;
    archive.compact_grant(&grant.handle, &[Some(DECODE_SESSION.to_owned())])?;
    checkpoint_truncate(archive.diagnostic_connection(), "decode seed")?;
    archive.check_integrity()?;
    Ok((grant.handle, DECODE_SESSION.to_owned()))
}

#[derive(Debug, Clone, Copy)]
struct DecodeBlockStats {
    blocks: u64,
    records: u64,
    uncompressed_bytes: u64,
    compressed_bytes: u64,
    frame_bytes: u64,
    header_len: u64,
}

fn decode_block_stats(archive: &CandidateStore) -> Result<DecodeBlockStats, String> {
    let (blocks, records, uncompressed, compressed, frame_bytes, header_len): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = archive
        .diagnostic_connection()
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(record_count), 0),
                    COALESCE(SUM(uncompressed_len), 0),
                    COALESCE(SUM(compressed_len), 0),
                    COALESCE(SUM(length(frame)), 0),
                    COALESCE(MIN(header_len), 0)
             FROM d10_compact_blocks",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .map_err(|error| format!("decode block stats: {error}"))?;
    Ok(DecodeBlockStats {
        blocks: blocks as u64,
        records: records as u64,
        uncompressed_bytes: uncompressed as u64,
        compressed_bytes: compressed as u64,
        frame_bytes: frame_bytes as u64,
        header_len: header_len as u64,
    })
}

struct DecodeMaxCandidateSeed {
    grant: GrantHandle,
    session: String,
    stats: DecodeBlockStats,
}

fn seed_decode_max_candidate(path: &Path) -> Result<DecodeMaxCandidateSeed, String> {
    let baseline_path = path.with_file_name("decode-baseline.sqlite");
    let baseline_pads = vec![DecodeRowPad::default(); MAX_BLOCK_RECORDS];
    let _ = seed_decode_candidate_rows(&baseline_path, &baseline_pads)?;
    let baseline_archive = CandidateStore::open_existing(&baseline_path)?;
    let baseline = decode_block_stats(&baseline_archive)?;
    assert_eq!(baseline.blocks, 1, "baseline decode seed must be one block");
    assert_eq!(
        baseline.records, MAX_BLOCK_RECORDS as u64,
        "baseline decode seed must hold 128 records"
    );
    assert!(
        baseline.uncompressed_bytes < MAX_BLOCK_UNCOMPRESSED_BYTES as u64,
        "baseline decode block must fit under the 256 KiB limit: {baseline:?}"
    );
    drop(baseline_archive);

    let extra = MAX_BLOCK_UNCOMPRESSED_BYTES as u64 - baseline.uncompressed_bytes;
    // Identity bytes occur three times in envelope/payload/metadata; event bytes
    // occur four times. Solve the exact encoded size with both bounded fields.
    let identity_capacity = MAX_BLOCK_RECORDS
        * 3
        * (DECODE_IDENTIFIER_FIELD_MAX_BYTES - DECODE_MIN_IDENTITY_FIELD_BYTES);
    let event_capacity = MAX_BLOCK_RECORDS * (DECODE_EVENT_ID_MAX_BYTES - 1 - 17);
    let mut event_extra = 0_usize;
    while 4 * event_extra as u64 > extra || !(extra - 4 * event_extra as u64).is_multiple_of(3) {
        event_extra += 1;
    }
    let identity_extra = ((extra - 4 * event_extra as u64) / 3) as usize;
    assert!(
        identity_extra <= identity_capacity,
        "identity padding exceeds valid identifier limits"
    );
    assert!(
        event_extra <= event_capacity,
        "event padding exceeds valid event-id limits"
    );
    let identity_each = identity_extra / MAX_BLOCK_RECORDS;
    let identity_remainder = identity_extra % MAX_BLOCK_RECORDS;
    let event_each = event_extra / MAX_BLOCK_RECORDS;
    let event_remainder = event_extra % MAX_BLOCK_RECORDS;
    let pads: Vec<DecodeRowPad> = (0..MAX_BLOCK_RECORDS)
        .map(|index| DecodeRowPad {
            identity_extra: identity_each + usize::from(index < identity_remainder),
            event_extra: event_each + usize::from(index < event_remainder),
        })
        .collect();
    let (grant, session) = seed_decode_candidate_rows(path, &pads)?;
    let archive = CandidateStore::open_existing(path)?;
    let stats = decode_block_stats(&archive)?;
    assert_eq!(
        stats.blocks, 1,
        "max decode seed must be one block: {stats:?}"
    );
    assert_eq!(
        stats.records, MAX_BLOCK_RECORDS as u64,
        "max decode seed must hold 128 records: {stats:?}"
    );
    assert_eq!(
        stats.uncompressed_bytes, MAX_BLOCK_UNCOMPRESSED_BYTES as u64,
        "max decode seed must hit the exact 256 KiB uncompressed limit: {stats:?}"
    );
    assert_eq!(
        stats.frame_bytes,
        stats.header_len + stats.compressed_bytes,
        "max decode frame length must match header plus compressed length: {stats:?}"
    );
    assert!(
        stats.header_len <= D10_MAX_HEADER_BYTES as u64,
        "max decode header exceeds the 1112-byte bound: {stats:?}"
    );
    assert!(
        stats.compressed_bytes <= MAX_BLOCK_COMPRESSED_BYTES as u64,
        "max decode compressed block exceeds the 512 KiB bound: {stats:?}"
    );
    assert!(
        stats.frame_bytes <= D10_MAX_FRAME_BYTES as u64,
        "max decode frame exceeds the D10 frame bound: {stats:?}"
    );
    Ok(DecodeMaxCandidateSeed {
        grant,
        session,
        stats,
    })
}

fn decode_max_read_measurement(
    archive: &CandidateStore,
    grant: &GrantHandle,
    session: &str,
) -> (u64, alloc::AllocationMeasurement, WorkTotals) {
    let owner = archive
        .authenticate_session(grant, Some(session.to_owned()))
        .expect("decode owner")
        .owner;
    let source_key = candidate_source_key(archive, D08R_SOURCE_A).expect("decode source key");
    let mut session_handle = grant.clone();
    session_handle.session_id = Some(session.to_owned());
    let (result, measurement) = alloc::measure(|| {
        let (rows, work) = query_candidate_rows(
            archive,
            D08R_SOURCE_A,
            Some(session),
            &[owner],
            false,
            MAX_BLOCK_RECORDS,
        )?;
        let first = rows
            .first()
            .ok_or_else(|| "decode query returned no rows".to_owned())?;
        let replay = archive
            .exact_replay(&session_handle, source_key, &first.event_id, first.revision)
            .map_err(|error| error.to_string())?;
        if replay.is_none() {
            return Err("bounded exact replay did not find the decoded candidate".to_owned());
        }
        Ok((rows, work))
    });
    let (rows, work) = result.expect("decode candidate query and external locator replay");
    assert_eq!(
        rows.len(),
        MAX_BLOCK_RECORDS,
        "decode query must return all 128 archived rows"
    );
    assert!(
        work.block_reads >= 1,
        "decode query must read archived block"
    );
    assert_eq!(
        work.decoded_records, MAX_BLOCK_RECORDS,
        "decode query must decode exactly 128 records"
    );
    assert_eq!(
        work.decoded_bytes, MAX_BLOCK_UNCOMPRESSED_BYTES,
        "decode query must decode the exact 256 KiB block"
    );
    (work.decoded_bytes as u64, measurement, work)
}

fn measure_rejected_query(
    path: &Path,
    grant: &GrantHandle,
    session: &str,
) -> (String, alloc::AllocationMeasurement) {
    let archive = CandidateStore::open_existing(path).expect("open rejected-declaration candidate");
    let owner = archive
        .authenticate_session(grant, Some(session.to_owned()))
        .expect("rejected-declaration owner")
        .owner;
    let (result, measurement) =
        alloc::measure(|| run_query_against(&archive, D08R_SOURCE_A, Some(session), &[owner]));
    let error = result.expect_err("oversized or corrupt declaration must be rejected");
    (error, measurement)
}

#[derive(Debug, Clone, Copy)]
struct ConcurrentDecodeMeasurement {
    readers: u64,
    max_heap_peak_bytes: u64,
    max_heap_retained_bytes: u64,
    max_alloc_calls: u64,
    decoded_records: u64,
    decoded_bytes: u64,
}

fn concurrent_decode_max_reads(
    path: &Path,
    grant: &GrantHandle,
    session: &str,
) -> Result<ConcurrentDecodeMeasurement, String> {
    let barrier = Barrier::new(DECODE_MEMORY_CONCURRENT_READERS);
    let outcomes = std::thread::scope(|scope| -> Result<Vec<_>, String> {
        let mut handles = Vec::with_capacity(DECODE_MEMORY_CONCURRENT_READERS);
        for reader in 0..DECODE_MEMORY_CONCURRENT_READERS {
            let barrier = &barrier;
            let grant = grant.clone();
            let session = session.to_owned();
            let path = path.to_path_buf();
            handles.push(scope.spawn(
                move || -> Result<(alloc::AllocationMeasurement, WorkTotals), String> {
                    let archive = CandidateStore::open_existing(&path)
                        .map_err(|error| format!("concurrent reader {reader} open: {error}"))?;
                    let owner = archive
                        .authenticate_session(&grant, Some(session.clone()))
                        .map_err(|error| format!("concurrent reader {reader} auth: {error:?}"))?
                        .owner;
                    barrier.wait();
                    let (result, measurement) = alloc::measure(|| {
                        query_candidate_rows(
                            &archive,
                            D08R_SOURCE_A,
                            Some(&session),
                            &[owner],
                            false,
                            MAX_BLOCK_RECORDS,
                        )
                    });
                    let (rows, work) = result
                        .map_err(|error| format!("concurrent reader {reader} query: {error}"))?;
                    if rows.len() != MAX_BLOCK_RECORDS
                        || work.decoded_records != MAX_BLOCK_RECORDS
                        || work.decoded_bytes != MAX_BLOCK_UNCOMPRESSED_BYTES
                    {
                        return Err(format!(
                            "concurrent reader {reader} produced unexpected rows/work: rows={} work={work:?}",
                            rows.len()
                        ));
                    }
                    Ok((measurement, work))
                },
            ));
        }
        let mut outcomes = Vec::with_capacity(DECODE_MEMORY_CONCURRENT_READERS);
        for handle in handles {
            outcomes.push(
                handle
                    .join()
                    .map_err(|_| "concurrent decode reader panicked".to_owned())??,
            );
        }
        Ok(outcomes)
    })?;
    let mut max_heap_peak_bytes = 0_u64;
    let mut max_heap_retained_bytes = 0_u64;
    let mut max_alloc_calls = 0_u64;
    let mut decoded_records = 0_u64;
    let mut decoded_bytes = 0_u64;
    for (measurement, work) in &outcomes {
        max_heap_peak_bytes = max_heap_peak_bytes.max(measurement.peak_delta_bytes);
        max_heap_retained_bytes = max_heap_retained_bytes.max(measurement.retained_delta_bytes);
        max_alloc_calls = max_alloc_calls.max(measurement.alloc_calls);
        decoded_records += work.decoded_records as u64;
        decoded_bytes += work.decoded_bytes as u64;
    }
    Ok(ConcurrentDecodeMeasurement {
        readers: outcomes.len() as u64,
        max_heap_peak_bytes,
        max_heap_retained_bytes,
        max_alloc_calls,
        decoded_records,
        decoded_bytes,
    })
}

#[test]
#[ignore]
fn v2_d08r_decode_memory_child_probe() {
    if env::var_os(MEMORY_CHILD_ENV).is_none() {
        return;
    }
    let scratch = Scratch::new("d08r-memory-child");
    let path = scratch.root.join("decode.sqlite");
    let seed = seed_decode_max_candidate(&path).expect("seed max decode child");
    let archive = CandidateStore::open_existing(&path).expect("reopen decode child");
    let (warm_decoded_bytes, _, _) =
        decode_max_read_measurement(&archive, &seed.grant, &seed.session);
    assert_eq!(warm_decoded_bytes, MAX_BLOCK_UNCOMPRESSED_BYTES as u64);
    let (_, pre_repeat_process_peak_kib) = alloc::process_memory_kib();

    let mut sequential_heap_peak_bytes = 0_u64;
    let mut sequential_heap_retained_bytes = 0_u64;
    let mut sequential_alloc_calls = 0_u64;
    let mut decoded_records = 0_u64;
    for _ in 0..DECODE_MEMORY_REPEAT_READS {
        let (decoded_bytes, measurement, work) =
            decode_max_read_measurement(&archive, &seed.grant, &seed.session);
        assert_eq!(decoded_bytes, MAX_BLOCK_UNCOMPRESSED_BYTES as u64);
        sequential_heap_peak_bytes =
            sequential_heap_peak_bytes.max(measurement.peak_delta_bytes.max(decoded_bytes));
        sequential_heap_retained_bytes =
            sequential_heap_retained_bytes.max(measurement.retained_delta_bytes);
        sequential_alloc_calls = sequential_alloc_calls.max(measurement.alloc_calls);
        decoded_records += work.decoded_records as u64;
    }
    let (_, sequential_process_peak_kib) = alloc::process_memory_kib();
    let concurrent = concurrent_decode_max_reads(&path, &seed.grant, &seed.session)
        .expect("concurrent decode max reads");
    let (_, concurrent_process_peak_kib) = alloc::process_memory_kib();
    let (rss_after_kib, post_peak_kib) = alloc::process_memory_kib();
    let process_peak_kib = pre_repeat_process_peak_kib
        .max(sequential_process_peak_kib)
        .max(concurrent_process_peak_kib)
        .max(post_peak_kib);
    let child_heap_peak_bytes = sequential_heap_peak_bytes.max(concurrent.max_heap_peak_bytes);
    let child_heap_retained_bytes =
        sequential_heap_retained_bytes.max(concurrent.max_heap_retained_bytes);
    let child_alloc_calls = sequential_alloc_calls.max(concurrent.max_alloc_calls);
    println!(
        "{MEMORY_CHILD_MARKER}process_peak_kib={process_peak_kib} pre_repeat_process_peak_kib={pre_repeat_process_peak_kib} sequential_process_peak_kib={sequential_process_peak_kib} concurrent_process_peak_kib={concurrent_process_peak_kib} rss_after_kib={rss_after_kib} child_heap_peak_bytes={child_heap_peak_bytes} child_heap_retained_bytes={child_heap_retained_bytes} child_alloc_calls={child_alloc_calls} sequential_heap_peak_bytes={sequential_heap_peak_bytes} sequential_heap_retained_bytes={sequential_heap_retained_bytes} sequential_alloc_calls={sequential_alloc_calls} concurrent_heap_peak_bytes={} concurrent_heap_retained_bytes={} concurrent_alloc_calls={} iterations={DECODE_MEMORY_REPEAT_READS} decoded_records={decoded_records} decoded_bytes={} concurrent_readers={} concurrent_decoded_records={} concurrent_decoded_bytes={} uncompressed_bytes={} compressed_bytes={} frame_bytes={} block_header_bytes={}",
        concurrent.max_heap_peak_bytes,
        concurrent.max_heap_retained_bytes,
        concurrent.max_alloc_calls,
        warm_decoded_bytes * DECODE_MEMORY_REPEAT_READS as u64,
        concurrent.readers,
        concurrent.decoded_records,
        concurrent.decoded_bytes,
        seed.stats.uncompressed_bytes,
        seed.stats.compressed_bytes,
        seed.stats.frame_bytes,
        seed.stats.header_len,
    );
}

#[derive(Debug, Clone, Copy)]
struct MemoryChildEvidence {
    process_peak_kib: u64,
    pre_repeat_process_peak_kib: u64,
    sequential_process_peak_kib: u64,
    concurrent_process_peak_kib: u64,
    child_heap_peak_bytes: u64,
    child_heap_retained_bytes: u64,
    child_alloc_calls: u64,
    sequential_heap_peak_bytes: u64,
    sequential_heap_retained_bytes: u64,
    sequential_alloc_calls: u64,
    concurrent_heap_peak_bytes: u64,
    concurrent_heap_retained_bytes: u64,
    concurrent_alloc_calls: u64,
    iterations: u64,
    decoded_records: u64,
    decoded_bytes: u64,
    concurrent_readers: u64,
    concurrent_decoded_records: u64,
    concurrent_decoded_bytes: u64,
    uncompressed_bytes: u64,
    compressed_bytes: u64,
    frame_bytes: u64,
    block_header_bytes: u64,
}

fn parse_memory_child_peak(stdout: &str) -> MemoryChildEvidence {
    let marker_line = stdout
        .lines()
        .find_map(|line| line.find(MEMORY_CHILD_MARKER).map(|offset| &line[offset..]))
        .expect("memory child peak marker");
    let fields: BTreeMap<&str, u64> = marker_line[MEMORY_CHILD_MARKER.len()..]
        .split_whitespace()
        .filter_map(|part| part.split_once('='))
        .map(|(key, value)| {
            (
                key,
                value.parse::<u64>().expect("numeric memory child field"),
            )
        })
        .collect();
    let field = |name: &str| {
        *fields
            .get(name)
            .unwrap_or_else(|| panic!("missing memory child field {name}"))
    };
    MemoryChildEvidence {
        process_peak_kib: field("process_peak_kib"),
        pre_repeat_process_peak_kib: field("pre_repeat_process_peak_kib"),
        sequential_process_peak_kib: field("sequential_process_peak_kib"),
        concurrent_process_peak_kib: field("concurrent_process_peak_kib"),
        child_heap_peak_bytes: field("child_heap_peak_bytes"),
        child_heap_retained_bytes: field("child_heap_retained_bytes"),
        child_alloc_calls: field("child_alloc_calls"),
        sequential_heap_peak_bytes: field("sequential_heap_peak_bytes"),
        sequential_heap_retained_bytes: field("sequential_heap_retained_bytes"),
        sequential_alloc_calls: field("sequential_alloc_calls"),
        concurrent_heap_peak_bytes: field("concurrent_heap_peak_bytes"),
        concurrent_heap_retained_bytes: field("concurrent_heap_retained_bytes"),
        concurrent_alloc_calls: field("concurrent_alloc_calls"),
        iterations: field("iterations"),
        decoded_records: field("decoded_records"),
        decoded_bytes: field("decoded_bytes"),
        concurrent_readers: field("concurrent_readers"),
        concurrent_decoded_records: field("concurrent_decoded_records"),
        concurrent_decoded_bytes: field("concurrent_decoded_bytes"),
        uncompressed_bytes: field("uncompressed_bytes"),
        compressed_bytes: field("compressed_bytes"),
        frame_bytes: field("frame_bytes"),
        block_header_bytes: field("block_header_bytes"),
    }
}

fn run_memory_child() -> MemoryChildEvidence {
    let executable = std::env::current_exe().expect("current test executable");
    let output = Command::new(executable)
        .args([
            "--ignored",
            MEMORY_CHILD_FILTER,
            "--nocapture",
            "--test-threads=1",
        ])
        .env(MEMORY_CHILD_ENV, "1")
        .output()
        .expect("run isolated candidate memory child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "candidate memory child failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    parse_memory_child_peak(&stdout)
}

#[test]
fn v2_d08r_decode_memory_proof_on_candidate() {
    let scratch = Scratch::new("d08r-memory");
    let path = scratch.root.join("decode.sqlite");
    let seed = seed_decode_max_candidate(&path).expect("seed max decode candidate");
    let archive = CandidateStore::open_existing(&path).expect("reopen max decode candidate");
    let (decoded_bytes, measurement, work) =
        decode_max_read_measurement(&archive, &seed.grant, &seed.session);
    let declared_stack_scratch = DECOMPRESS_STACK_SCRATCH_BYTES as u64;
    assert!(declared_stack_scratch > 0);
    assert_eq!(decoded_bytes, MAX_BLOCK_UNCOMPRESSED_BYTES as u64);
    assert_eq!(work.decoded_records, MAX_BLOCK_RECORDS);
    assert_eq!(
        seed.stats.uncompressed_bytes,
        MAX_BLOCK_UNCOMPRESSED_BYTES as u64
    );
    assert_eq!(seed.stats.records, MAX_BLOCK_RECORDS as u64);
    assert!(
        measurement.peak_delta_bytes >= decoded_bytes,
        "decode peak must cover decoded block bytes: {measurement:?} decoded={decoded_bytes}"
    );
    assert!(measurement.retained_delta_bytes > 0);
    assert!(measurement.alloc_calls > 0);
    assert!(seed.stats.compressed_bytes > 0);
    // External locator mode moves per-record digests/replay keys out of the
    // compact block into a separately bounded locator map. This remains a
    // maximum decoded-size block; its compressed size is not a near-incompressible
    // frame claim. The allocation measurement also exercises exact replay so
    // the external map and authorized block data are both included.
    assert!(
        seed.stats.frame_bytes >= seed.stats.compressed_bytes
            && seed.stats.frame_bytes <= D10_MAX_FRAME_BYTES as u64
    );
    let locator_map_bytes: i64 = archive
        .diagnostic_connection()
        .query_row(
            "SELECT COALESCE(SUM(length(locator_frame)), 0) FROM d14_locator_maps",
            [],
            |row| row.get(0),
        )
        .expect("locator map size");
    println!(
        "D08R_DECODE_MEMORY case=max_candidate_block frame_limit_bytes={D10_MAX_FRAME_BYTES} max_header_bytes={D10_MAX_HEADER_BYTES} max_records={MAX_BLOCK_RECORDS} max_uncompressed_bytes={MAX_BLOCK_UNCOMPRESSED_BYTES} max_compressed_bytes={MAX_BLOCK_COMPRESSED_BYTES} block_header_bytes={} compressed_bytes={} frame_bytes={} locator_map_bytes={locator_map_bytes} block_reads={} decoded_records={} decoded_bytes={decoded_bytes} peak_requested_bytes={} retained_requested_bytes={} bytes_allocated={} alloc_calls={} dealloc_calls={} realloc_calls={} declared_stack_scratch_bytes={declared_stack_scratch} input=distinct_pseudorandom_valid_identifiers_repeated_by_d10",
        seed.stats.header_len,
        seed.stats.compressed_bytes,
        seed.stats.frame_bytes,
        work.block_reads,
        work.decoded_records,
        measurement.peak_delta_bytes,
        measurement.retained_delta_bytes,
        measurement.bytes_allocated,
        measurement.alloc_calls,
        measurement.dealloc_calls,
        measurement.realloc_calls,
    );

    checkpoint_truncate(archive.diagnostic_connection(), "decode corruption setup")
        .expect("checkpoint decode candidate");
    drop(archive);

    // Stored header declarations one over each D10 limit must fail closed
    // before fetching the frame BLOB.
    for (name, assignment) in [
        ("record_count_over", "record_count = 129"),
        ("uncompressed_len_over", "uncompressed_len = 262145"),
        ("compressed_len_over", "compressed_len = 524289"),
        ("header_len_over", "header_len = 1113"),
    ] {
        let variant_path = scratch.root.join(format!("decode-header-{name}.sqlite"));
        copy_family(&path, &variant_path).expect("copy header bounds candidate");
        {
            let connection = Connection::open(&variant_path).expect("open header bounds case");
            connection
                .execute_batch("PRAGMA ignore_check_constraints = ON;")
                .expect("allow one-over stored header");
            let changed = connection
                .execute(
                    &format!(
                        "UPDATE d10_compact_blocks SET {assignment} WHERE block_id = (SELECT MIN(block_id) FROM d10_compact_blocks)"
                    ),
                    [],
                )
                .expect("store one-over header declaration");
            assert_eq!(changed, 1);
            connection
                .execute_batch("PRAGMA ignore_check_constraints = OFF;")
                .expect("restore constraints");
            checkpoint_truncate(&connection, "header bounds corruption")
                .expect("checkpoint header bounds case");
        }
        let (error, rejected_measurement) =
            measure_rejected_query(&variant_path, &seed.grant, &seed.session);
        assert!(
            error.contains("stored compact header bounds"),
            "unexpected {name} error: {error}"
        );
        assert!(
            rejected_measurement.bytes_allocated < DECODE_PREDECODE_REJECTION_MAX_BYTES,
            "{name} must reject before loading/decoding: {rejected_measurement:?}"
        );
        assert!(
            rejected_measurement.peak_delta_bytes < DECODE_PREDECODE_REJECTION_MAX_BYTES,
            "{name} must not contribute a large peak allocation: {rejected_measurement:?}"
        );
        println!(
            "D08R_DECODE_MEMORY case=stored_header_bounds name={name} error={error} bytes_allocated={} peak_delta_bytes={} alloc_calls={} predecode_rejection_limit_bytes={DECODE_PREDECODE_REJECTION_MAX_BYTES}",
            rejected_measurement.bytes_allocated,
            rejected_measurement.peak_delta_bytes,
            rejected_measurement.alloc_calls,
        );
    }

    // Frame length one over the D10 maximum must be rejected from SQLite
    // metadata before selecting the frame BLOB.
    let oversize_len = D10_MAX_FRAME_BYTES + 1;
    {
        let oversize_path = scratch.root.join("decode-oversize-frame.sqlite");
        copy_family(&path, &oversize_path).expect("copy oversize frame candidate");
        {
            let connection = Connection::open(&oversize_path).expect("open oversize frame case");
            connection
                .execute_batch("PRAGMA ignore_check_constraints = ON;")
                .expect("allow oversize frame");
            let changed = connection
                .execute(
                    "UPDATE d10_compact_blocks
                     SET header_len = ?1, compressed_len = ?2, frame = zeroblob(?3)
                     WHERE block_id = (SELECT MIN(block_id) FROM d10_compact_blocks)",
                    [
                        D10_MAX_HEADER_BYTES as i64,
                        MAX_BLOCK_COMPRESSED_BYTES as i64,
                        oversize_len as i64,
                    ],
                )
                .expect("store oversize frame");
            assert_eq!(changed, 1);
            connection
                .execute_batch("PRAGMA ignore_check_constraints = OFF;")
                .expect("restore constraints");
            checkpoint_truncate(&connection, "oversize frame corruption")
                .expect("checkpoint oversize frame case");
        }
        let (oversize_error, oversize_measurement) =
            measure_rejected_query(&oversize_path, &seed.grant, &seed.session);
        assert!(
            oversize_error.contains("frame length") || oversize_error.contains("frame BLOB"),
            "unexpected oversize frame error: {oversize_error}"
        );
        assert!(
            oversize_measurement.bytes_allocated < DECODE_PREDECODE_REJECTION_MAX_BYTES,
            "oversized frame BLOB must not be loaded: {oversize_measurement:?}"
        );
        assert!(
            oversize_measurement.peak_delta_bytes < DECODE_PREDECODE_REJECTION_MAX_BYTES,
            "oversized frame BLOB must not contribute to peak allocation: {oversize_measurement:?}"
        );
        println!(
            "D08R_DECODE_MEMORY case=oversize_frame frame_len={oversize_len} limit={D10_MAX_FRAME_BYTES} error={oversize_error} bytes_allocated={} peak_delta_bytes={} alloc_calls={} predecode_rejection_limit_bytes={DECODE_PREDECODE_REJECTION_MAX_BYTES}",
            oversize_measurement.bytes_allocated,
            oversize_measurement.peak_delta_bytes,
            oversize_measurement.alloc_calls,
        );
    }

    // Corrupt in-frame declarations must fail in header parsing before the
    // bounded decompressor allocates its declared payload length.
    let frame_cases: [(&str, usize, Vec<u8>, &str); 4] = [
        ("frame_magic", 0, vec![0; 8], "compact magic"),
        (
            "frame_record_count_over",
            D10_RECORD_COUNT_OFFSET,
            (MAX_BLOCK_RECORDS as u16 + 1).to_le_bytes().to_vec(),
            "record count exceeds",
        ),
        (
            "frame_uncompressed_len_over",
            D10_UNCOMPRESSED_LEN_OFFSET,
            (MAX_BLOCK_UNCOMPRESSED_BYTES as u32 + 1)
                .to_le_bytes()
                .to_vec(),
            "uncompressed length exceeds",
        ),
        (
            "frame_compressed_len_over",
            D10_COMPRESSED_LEN_OFFSET,
            (MAX_BLOCK_COMPRESSED_BYTES as u32 + 1)
                .to_le_bytes()
                .to_vec(),
            "compressed length exceeds",
        ),
    ];
    for (name, offset, replacement, expected_error) in frame_cases {
        let variant_path = scratch.root.join(format!("decode-{name}.sqlite"));
        copy_family(&path, &variant_path).expect("copy corrupt frame candidate");
        let mut frame: Vec<u8>;
        {
            let connection = Connection::open(&variant_path).expect("open corrupt frame case");
            frame = connection
                .query_row(
                    "SELECT frame FROM d10_compact_blocks WHERE block_id = (SELECT MIN(block_id) FROM d10_compact_blocks)",
                    [],
                    |row| row.get(0),
                )
                .expect("load valid frame for corruption");
            let end = offset + replacement.len();
            frame[offset..end].copy_from_slice(&replacement);
            if name == "frame_record_count_over" {
                // D10 fixed header: metadata_version u16 at bytes 12..14 and
                // record_count u16 at bytes 14..16 (different from evidence_codec).
                assert_eq!(
                    u16::from_le_bytes([
                        frame[D10_METADATA_VERSION_OFFSET],
                        frame[D10_METADATA_VERSION_OFFSET + 1],
                    ]),
                    D10_METADATA_VERSION,
                    "record-count one-over must preserve the valid metadata version"
                );
                assert_eq!(
                    u16::from_le_bytes([
                        frame[D10_RECORD_COUNT_OFFSET],
                        frame[D10_RECORD_COUNT_OFFSET + 1],
                    ]),
                    MAX_BLOCK_RECORDS as u16 + 1,
                    "record-count one-over must decode to 129 in the D10 u16 field"
                );
            }
            let changed = connection
                .execute(
                    "UPDATE d10_compact_blocks SET frame = ?1 WHERE block_id = (SELECT MIN(block_id) FROM d10_compact_blocks)",
                    [frame.as_slice()],
                )
                .expect("store corrupt frame declaration");
            assert_eq!(changed, 1);
            checkpoint_truncate(&connection, "corrupt frame declaration")
                .expect("checkpoint corrupt frame case");
        }
        let frame_len = frame.len() as u64;
        let allocation_bound = frame_len + MAX_BLOCK_UNCOMPRESSED_BYTES as u64;
        let (error, rejected_measurement) =
            measure_rejected_query(&variant_path, &seed.grant, &seed.session);
        assert!(
            error.contains(expected_error),
            "unexpected {name} error: {error}"
        );
        assert!(
            rejected_measurement.bytes_allocated < allocation_bound,
            "{name} must reject before bounded decompression allocation: {rejected_measurement:?} bound={allocation_bound}"
        );
        assert!(
            rejected_measurement.peak_delta_bytes < allocation_bound,
            "{name} must not add declared decompression allocation to peak: {rejected_measurement:?} bound={allocation_bound}"
        );
        println!(
            "D08R_DECODE_MEMORY case=corrupt_frame_declaration name={name} frame_len={frame_len} error={error} bytes_allocated={} peak_delta_bytes={} alloc_calls={} predecompress_allocation_bound={allocation_bound}",
            rejected_measurement.bytes_allocated,
            rejected_measurement.peak_delta_bytes,
            rejected_measurement.alloc_calls,
        );
    }

    let child = run_memory_child();
    assert!(child.process_peak_kib > 0);
    assert_eq!(child.iterations, DECODE_MEMORY_REPEAT_READS as u64);
    assert_eq!(
        child.concurrent_readers,
        DECODE_MEMORY_CONCURRENT_READERS as u64
    );
    assert_eq!(
        child.decoded_records,
        DECODE_MEMORY_REPEAT_READS as u64 * MAX_BLOCK_RECORDS as u64
    );
    assert_eq!(
        child.concurrent_decoded_records,
        DECODE_MEMORY_CONCURRENT_READERS as u64 * MAX_BLOCK_RECORDS as u64
    );
    assert_eq!(
        child.concurrent_decoded_bytes,
        DECODE_MEMORY_CONCURRENT_READERS as u64 * MAX_BLOCK_UNCOMPRESSED_BYTES as u64
    );
    assert_eq!(
        child.decoded_bytes,
        DECODE_MEMORY_REPEAT_READS as u64 * MAX_BLOCK_UNCOMPRESSED_BYTES as u64
    );
    assert_eq!(
        child.uncompressed_bytes,
        MAX_BLOCK_UNCOMPRESSED_BYTES as u64
    );
    assert_eq!(child.compressed_bytes, seed.stats.compressed_bytes);
    assert_eq!(child.frame_bytes, seed.stats.frame_bytes);
    assert_eq!(child.block_header_bytes, seed.stats.header_len);
    assert!(child.child_alloc_calls > 0);
    assert_eq!(
        child.child_alloc_calls,
        child
            .sequential_alloc_calls
            .max(child.concurrent_alloc_calls)
    );
    assert_eq!(
        child.child_heap_peak_bytes,
        child
            .sequential_heap_peak_bytes
            .max(child.concurrent_heap_peak_bytes)
    );
    assert_eq!(
        child.child_heap_retained_bytes,
        child
            .sequential_heap_retained_bytes
            .max(child.concurrent_heap_retained_bytes)
    );
    assert!(child.process_peak_kib >= child.pre_repeat_process_peak_kib);

    let measured_peak = measurement
        .peak_delta_bytes
        .max(child.sequential_heap_peak_bytes)
        .max(child.concurrent_heap_peak_bytes);
    let measured_retained = measurement
        .retained_delta_bytes
        .max(child.sequential_heap_retained_bytes)
        .max(child.concurrent_heap_retained_bytes);
    let process_peak_kib = child
        .process_peak_kib
        .max(child.sequential_process_peak_kib)
        .max(child.concurrent_process_peak_kib);
    let (limit_peak, limit_retained, limit_stack, limit_process) = match DECODE_MEMORY_APPROVAL {
        DecodeMemoryApproval::Approved {
            max_peak_requested_bytes,
            max_retained_requested_bytes,
            max_stack_scratch_bytes,
            max_process_peak_kib,
        } => (
            max_peak_requested_bytes,
            max_retained_requested_bytes,
            max_stack_scratch_bytes,
            max_process_peak_kib,
        ),
        DecodeMemoryApproval::Missing => panic!("owner decode-memory approval is not configured"),
    };
    let verdict = decode_memory_verdict(
        DECODE_MEMORY_APPROVAL,
        measured_peak,
        measured_retained,
        declared_stack_scratch,
        process_peak_kib,
    );
    assert!(
        verdict.is_pass(),
        "owner-approved decode-memory qualification must pass: verdict={verdict:?} measured_peak={measured_peak} measured_retained={measured_retained} stack={declared_stack_scratch} process_peek={process_peak_kib} limits=({limit_peak},{limit_retained},{limit_stack},{limit_process})"
    );
    println!(
        "{MEMORY_EVIDENCE_MARKER}strict_decode_memory_bound_status=PASS approval=Approved approval_status={DECODE_MEMORY_APPROVAL:?} status={} owner_decision={OWNER_DECODE_MEMORY_DECISION} approval_scope=isolated_candidate_bound_decoder_probe production_safety=false limits_inclusive=true max_peak_requested_bytes={limit_peak} max_retained_requested_bytes={limit_retained} max_stack_scratch_bytes={limit_stack} max_process_peak_kib={limit_process} measured_peak_requested_bytes={measured_peak} measured_retained_requested_bytes={measured_retained} declared_stack_scratch_bytes={declared_stack_scratch} measured_process_peak_kib={process_peak_kib} per_decoder_single_peak_requested_bytes={} per_decoder_single_retained_requested_bytes={} per_decoder_sequential_peak_requested_bytes={} per_decoder_sequential_retained_requested_bytes={} per_decoder_sequential_alloc_calls={} per_decoder_concurrent_peak_requested_bytes={} per_decoder_concurrent_retained_requested_bytes={} per_decoder_concurrent_alloc_calls={} concurrent_readers={} concurrent_decoded_records={} concurrent_decoded_bytes={} whole_process_pre_repeat_peak_kib={} whole_process_sequential_peak_kib={} whole_process_concurrent_peak_kib={} whole_process_peak_kib={} uncompressed_bytes={} compressed_bytes={} frame_bytes={} block_header_bytes={} blocks=1 decoded_records={} measured_is_approved_ceiling=false",
        verdict.label(),
        measurement.peak_delta_bytes,
        measurement.retained_delta_bytes,
        child.sequential_heap_peak_bytes,
        child.sequential_heap_retained_bytes,
        child.sequential_alloc_calls,
        child.concurrent_heap_peak_bytes,
        child.concurrent_heap_retained_bytes,
        child.concurrent_alloc_calls,
        child.concurrent_readers,
        child.concurrent_decoded_records,
        child.concurrent_decoded_bytes,
        child.pre_repeat_process_peak_kib,
        child.sequential_process_peak_kib,
        child.concurrent_process_peak_kib,
        child.process_peak_kib,
        seed.stats.uncompressed_bytes,
        seed.stats.compressed_bytes,
        seed.stats.frame_bytes,
        seed.stats.header_len,
        work.decoded_records,
    );
}

#[test]
fn v2_d08r_decode_memory_approval_controls() {
    // Owner decision 2026-12-23 ceilings are inclusive: each exact limit
    // passes and each one-over value blocks independently.
    let approval = OWNER_APPROVED_DECODE_MEMORY_APPROVAL;
    let DecodeMemoryApproval::Approved {
        max_peak_requested_bytes,
        max_retained_requested_bytes,
        max_stack_scratch_bytes,
        max_process_peak_kib,
    } = approval
    else {
        panic!("owner decode-memory approval must be configured");
    };
    assert_eq!(max_peak_requested_bytes, 1_048_576);
    assert_eq!(max_retained_requested_bytes, 524_288);
    assert_eq!(max_stack_scratch_bytes, 32_768);
    assert_eq!(max_process_peak_kib, 65_536);
    assert_eq!(
        decode_memory_verdict(
            approval,
            max_peak_requested_bytes,
            max_retained_requested_bytes,
            max_stack_scratch_bytes,
            max_process_peak_kib,
        ),
        ProofVerdict::Pass
    );
    let over_cases = [
        (
            "peak_requested_bytes",
            (
                max_peak_requested_bytes + 1,
                max_retained_requested_bytes,
                max_stack_scratch_bytes,
                max_process_peak_kib,
            ),
        ),
        (
            "retained_requested_bytes",
            (
                max_peak_requested_bytes,
                max_retained_requested_bytes + 1,
                max_stack_scratch_bytes,
                max_process_peak_kib,
            ),
        ),
        (
            "stack_scratch_bytes",
            (
                max_peak_requested_bytes,
                max_retained_requested_bytes,
                max_stack_scratch_bytes + 1,
                max_process_peak_kib,
            ),
        ),
        (
            "process_peak_kib",
            (
                max_peak_requested_bytes,
                max_retained_requested_bytes,
                max_stack_scratch_bytes,
                max_process_peak_kib + 1,
            ),
        ),
    ];
    for (name, (peak, retained, stack, process)) in over_cases {
        assert_eq!(
            decode_memory_verdict(approval, peak, retained, stack, process),
            ProofVerdict::Blocked(
                "decoder allocation, stack scratch, or process peak exceeded the approved numeric limit"
            ),
            "one-over {name} must block"
        );
    }
    assert_eq!(
        decode_memory_verdict(
            DecodeMemoryApproval::Missing,
            max_peak_requested_bytes,
            max_retained_requested_bytes,
            max_stack_scratch_bytes,
            max_process_peak_kib,
        ),
        ProofVerdict::Blocked(
            "no independently reviewed numeric decode-memory limit; measured allocation is not an approved ceiling"
        )
    );
}

#[test]
fn v2_d08r_decode_memory_negative_verdict_blocks_candidate_number() {
    // Record explicitly that raw measured candidate numbers without owner
    // approval cannot become a PASS.
    let verdict = decode_memory_verdict(
        DecodeMemoryApproval::Missing,
        512 * 1024,
        384 * 1024,
        DECOMPRESS_STACK_SCRATCH_BYTES as u64,
        8 * 1024,
    );
    assert!(matches!(verdict, ProofVerdict::Blocked(_)));
    assert!(!verdict.is_pass());
}
