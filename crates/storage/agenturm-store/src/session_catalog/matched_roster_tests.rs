//! In-process C10 diagnostic only; not a distinct-release comparison.

use super::*;

const ARMS: [&str; 5] = [
    "indexed",
    "hybrid",
    "hybrid_batched_max_sequence",
    "hybrid_batched_max_sequence_cached_relationship",
    "hybrid_cached_relationship_worker_presence",
];
const ORDERS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
    [1, 0, 2],
    [0, 2, 1],
];
// Balanced positions and predecessor pairs for the four-arm experiment.
const RELATIONSHIP_ORDERS: [[usize; 4]; 4] =
    [[0, 1, 3, 2], [1, 2, 0, 3], [2, 3, 1, 0], [3, 0, 2, 1]];
const WORKER_ORDERS: [[usize; 3]; 6] = [
    [0, 3, 4],
    [3, 4, 0],
    [4, 0, 3],
    [4, 3, 0],
    [3, 0, 4],
    [0, 4, 3],
];

fn assert_visible_page_parity(left: &SessionPage, right: &SessionPage) {
    // Snapshot IDs/incarnations and receipt sequences are store-specific.
    // Keep every visible row field, retained count, and continuation key.
    let without_store_tokens = |page: &SessionPage| {
        let mut page = page.clone();
        page.snapshot_id = Default::default();
        if let Some(position) = &mut page.next_before {
            position.snapshot_id = Default::default();
        }
        for row in &mut page.sessions {
            row.review_version.receipt_sequence = 0;
            row.review_version.read_incarnation = None;
        }
        page
    };
    assert!(left.next_before.is_some());
    assert_eq!(without_store_tokens(left), without_store_tokens(right));
}

fn matched_roster<const N: usize>(observations: usize, repeats: usize, orders: &[[usize; N]]) {
    let fixture = Fixture::new();
    let indexed = fixture.0.join("indexed.sqlite");
    let compact = fixture.0.join("compact.sqlite");
    let trial = fixture.0.join("matched-trial.sqlite");
    let mut legacy = Store::open(&indexed).unwrap();
    let mut dense = CompactStore::create_fresh(&compact).unwrap();
    let seed_start = Instant::now();
    // Give both formats identical batches, source cursors, and append event.
    let cursor = for_each_roster_seed_batch(observations, |batch, inserted| {
        assert_eq!(
            legacy.commit_batch(batch).unwrap(),
            CommitOutcome::Committed { inserted }
        );
        assert_eq!(dense.admit_batch(batch).unwrap().inserted(), inserted);
    });
    finish_build(&mut legacy, 4096);
    assert!(super::super::backfill::is_ready(&legacy.connection).unwrap());
    checkpoint(&legacy);
    let truncate_status: (i64, i64, i64) = dense
        .diagnostic_connection()
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(truncate_status, (0, 0, 0));
    drop(legacy);
    drop(dense);
    eprintln!("matched_fixture_seed_ms={:.3}", ms(seed_start.elapsed()));

    let query = SessionQuery::latest(200);
    let event = compact_append(&cursor);
    let mut samples: [Vec<f64>; ARMS.len()] = std::array::from_fn(|_| Vec::with_capacity(repeats));
    let mut work = serde_json::Map::new();
    for round in 0..repeats {
        let mut pages: [Option<SessionPage>; ARMS.len()] = std::array::from_fn(|_| None);
        for arm in orders[round % orders.len()] {
            remove_sqlite_trial(&trial);
            std::fs::copy(if arm == 0 { &indexed } else { &compact }, &trial).unwrap();
            let page = if arm == 0 {
                let mut writer = Store::open(&trial).unwrap();
                assert_eq!(writer.query_sessions(&query).unwrap().sessions.len(), 200);
                assert_eq!(
                    writer.commit_batch(&event).unwrap(),
                    CommitOutcome::Committed { inserted: 1 }
                );
                let start = Instant::now();
                let page = writer.query_sessions(&query).unwrap();
                samples[arm].push(ms(start.elapsed()));
                page
            } else {
                let mut writer = CompactStore::open_existing(&trial).unwrap();
                writer.configure_hybrid_session_index_for_test().unwrap();
                let _hybrid_guard = crate::v2_history::use_hybrid_session_index_for_test();
                let read = |writer: &CompactStore| match arm {
                    1 => writer.query_sessions(&query).unwrap(),
                    2 => crate::v2_roster::query_sessions_batched_max_sequence_for_test(
                        writer.diagnostic_connection(),
                        &query,
                    )
                    .unwrap(),
                    3 => {
                        crate::v2_roster::query_sessions_batched_with_cached_relationship_for_test(
                            writer.diagnostic_connection(),
                            &query,
                        )
                        .unwrap()
                    }
                    4 => crate::v2_roster::query_sessions_with_worker_presence_for_test(
                        writer.diagnostic_connection(),
                        &query,
                    )
                    .unwrap(),
                    _ => unreachable!("indexed arm is handled separately"),
                };
                assert_eq!(read(&writer).sessions.len(), 200);
                assert_eq!(writer.admit_batch(&event).unwrap().inserted(), 1);
                let start = Instant::now();
                let page = read(&writer);
                samples[arm].push(ms(start.elapsed()));
                if round == 0 {
                    let guard = crate::v2_roster::roster_work::trace_guard();
                    assert_eq!(read(&writer), page);
                    let stats = crate::v2_roster::roster_work::snapshot().to_json();
                    drop(guard);
                    assert_eq!(
                        stats["points"]["max_sequence"]["calls"].as_u64(),
                        Some(if arm == 1 { 200 } else { 1 })
                    );
                    assert_eq!(
                        stats["total_queries"].as_u64(),
                        Some(match arm {
                            1 => 805,
                            4 => 407,
                            _ => 606,
                        })
                    );
                    assert_eq!(stats["points"]["relationship"]["calls"].as_u64(), Some(200));
                    assert_eq!(
                        stats["points"]["worker_presence"]["calls"].as_u64(),
                        Some(u64::from(arm == 4))
                    );
                    assert_eq!(
                        stats["points"]["worker"]["calls"].as_u64(),
                        Some(if arm == 4 { 0 } else { 200 })
                    );
                    work.insert(ARMS[arm].into(), stats);
                }
                page
            };
            assert_eq!(page.sessions.len(), 200);
            assert_eq!(page.sessions[0].observed_at_unix_ns, 100_000);
            pages[arm] = Some(page);
            remove_sqlite_trial(&trial);
        }
        let mut hybrid_pages = pages[1..].iter().flatten();
        let reference = hybrid_pages.next().unwrap();
        for page in hybrid_pages {
            assert_eq!(reference, page, "full hybrid page and tokens must match");
        }
        assert_visible_page_parity(pages[0].as_ref().unwrap(), reference);
    }
    let results: serde_json::Map<_, _> = ARMS.into_iter().zip(samples).filter(|(_, raw)| !raw.is_empty()).map(|(name, raw)| {
        let mut sorted = raw.clone();
        sorted.sort_by(f64::total_cmp);
        (name.into(), serde_json::json!({"refresh_ms": raw, "p50_ms": median(&sorted), "p95_ms": sorted[(repeats * 95).div_ceil(100) - 1]}))
    }).collect();
    eprintln!(
        "C10_MATCHED_ROSTER_DIAGNOSTIC {}",
        serde_json::json!({
            "observations": observations,
            "repeats": repeats,
            "arms": results,
            "diagnostics": work,
            "hybrid_exact_page_parity": true,
            "indexed_visible_page_parity": true,
            "qualified": false,
            "diagnostic_only": true,
        })
    );
}

#[test]
fn roster_matched_indexed_and_hybrid_fixture_has_parity() {
    matched_roster(4096, 1, &ORDERS);
}

#[test]
#[ignore = "test-only release diagnostic with a matched million-observation fixture"]
fn benchmark_matched_indexed_hybrid_and_batched_roster() {
    matched_roster(1_000_000, 6, &ORDERS);
}

#[test]
fn roster_cached_relationship_preserves_results_after_correction() {
    let fixture = Fixture::new();
    let mut writer = CompactStore::create_fresh(fixture.db()).unwrap();
    let mut relation = event("rel", "shared", 10);
    relation.kind = ObservationKind::Relationship {
        relationship_kind: RelationshipKind::Delegated,
        parent_session_id: "old-parent".into(),
    };
    writer
        .admit_batch(&batch(
            "harness.fixture0",
            None,
            "seed",
            vec![relation.clone()],
        ))
        .unwrap();
    let mut other_relation = relation.clone();
    other_relation.kind = ObservationKind::Relationship {
        relationship_kind: RelationshipKind::Forked,
        parent_session_id: "other-parent".into(),
    };
    writer
        .admit_batch(&batch(
            "harness.fixture1",
            None,
            "seed",
            vec![other_relation, event("activity", "no-parent", 11)],
        ))
        .unwrap();
    writer.configure_hybrid_session_index_for_test().unwrap();
    let _hybrid_guard = crate::v2_history::use_hybrid_session_index_for_test();
    let query = SessionQuery::latest(10);
    let compare = |writer: &CompactStore, parent: &str| {
        let ordinary = writer.query_sessions(&query).unwrap();
        let cached = crate::v2_roster::query_sessions_batched_with_cached_relationship_for_test(
            writer.diagnostic_connection(),
            &query,
        )
        .unwrap();
        assert_eq!(ordinary, cached);
        assert_eq!(cached.sessions.len(), 3);
        for (source, session, expected) in [
            ("harness.fixture0", "shared", Some(parent)),
            ("harness.fixture1", "shared", Some("other-parent")),
            ("harness.fixture1", "no-parent", None),
        ] {
            let row = cached
                .sessions
                .iter()
                .find(|row| row.harness_id.as_str() == source && row.session_id == session)
                .unwrap();
            assert_eq!(row.parent_session_id.as_deref(), expected);
        }
    };
    compare(&writer, "old-parent");
    relation.revision = 1;
    relation.observed_at_unix_ns = 12;
    relation.kind = ObservationKind::Relationship {
        relationship_kind: RelationshipKind::Forked,
        parent_session_id: "new-parent".into(),
    };
    writer
        .admit_batch(&batch(
            "harness.fixture0",
            Some("seed"),
            "corrected",
            vec![relation],
        ))
        .unwrap();
    compare(&writer, "new-parent");
}

#[test]
fn roster_cached_relationship_matched_page_parity() {
    matched_roster(4096, 1, &RELATIONSHIP_ORDERS);
}

#[test]
#[ignore = "test-only release diagnostic isolating relationship statement preparation"]
fn benchmark_matched_roster_cached_relationship() {
    matched_roster(1_000_000, 8, &RELATIONSHIP_ORDERS);
}

#[test]
fn roster_worker_presence_preserves_nonempty_corrected_truncated_results() {
    let fixture = Fixture::new();
    let mut store = CompactStore::create_fresh(fixture.db()).unwrap();
    let worker = |n: u64, revision: u32| {
        let mut row = event(
            &format!("worker-event-{n:03}"),
            "shared",
            10 + n + 100 * u64::from(revision),
        );
        row.revision = revision;
        row.identity.worker_id = Some(format!("worker-{n:03}"));
        row.identity.turn_id = Some("turn".into());
        row.kind = ObservationKind::Lifecycle {
            state: if revision == 0 { "running" } else { "failed" }.into(),
            reason_code: None,
        };
        row
    };
    store
        .admit_batch(&batch(
            "harness.fixture0",
            None,
            "initial",
            (0..65).map(|n| worker(n, 0)).collect(),
        ))
        .unwrap();
    store
        .admit_batch(&batch(
            "harness.fixture1",
            None,
            "other",
            vec![event("other-source", "shared", 2)],
        ))
        .unwrap();
    store
        .admit_batch(&batch(
            "harness.fixture0",
            Some("initial"),
            "corrected",
            vec![worker(0, 1)],
        ))
        .unwrap();
    store.configure_hybrid_session_index_for_test().unwrap();
    let _hybrid_guard = crate::v2_history::use_hybrid_session_index_for_test();
    let query = SessionQuery::latest(10);
    let expected = store.query_sessions(&query).unwrap();
    let guard = crate::v2_roster::roster_work::trace_guard();
    let actual = crate::v2_roster::query_sessions_with_worker_presence_for_test(
        store.diagnostic_connection(),
        &query,
    )
    .unwrap();
    let trace = crate::v2_roster::roster_work::snapshot().to_json();
    drop(guard);
    assert_eq!(trace["points"]["worker"]["calls"].as_u64(), Some(1));
    assert_eq!(
        trace["points"]["worker_presence"]["calls"].as_u64(),
        Some(1)
    );
    assert_eq!(actual, expected);
    assert_eq!(actual.sessions.len(), 2);
    assert_eq!(actual.sessions[0].worker_lifecycles[0].state, "failed");
    assert_eq!(actual.sessions[0].worker_lifecycles.len(), 64);
    assert!(actual.sessions[0].worker_lifecycles_truncated);
    assert!(actual.sessions[1].worker_lifecycles.is_empty());
}

#[test]
fn roster_worker_presence_matched_page_parity() {
    matched_roster(4096, 1, &WORKER_ORDERS);
}

#[test]
#[ignore = "test-only release diagnostic for worker-sparse matched roster pages"]
fn benchmark_matched_roster_worker_presence() {
    matched_roster(1_000_000, 6, &WORKER_ORDERS);
}
