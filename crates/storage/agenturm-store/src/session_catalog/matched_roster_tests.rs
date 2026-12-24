//! In-process C10 diagnostic only; not a distinct-release comparison.

use super::*;

const ARMS: [&str; 3] = ["indexed", "hybrid", "hybrid_batched_max_sequence"];
const ORDERS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
    [1, 0, 2],
    [0, 2, 1],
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

fn matched_roster(observations: usize, repeats: usize) {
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
    let mut samples: [Vec<f64>; 3] = std::array::from_fn(|_| Vec::with_capacity(repeats));
    let mut work = serde_json::Map::new();
    for round in 0..repeats {
        let mut pages: [Option<SessionPage>; 3] = [None, None, None];
        for arm in ORDERS[round % ORDERS.len()] {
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
                let read = |writer: &CompactStore| {
                    if arm == 1 {
                        writer.query_sessions(&query).unwrap()
                    } else {
                        crate::v2_roster::query_sessions_batched_max_sequence_for_test(
                            writer.diagnostic_connection(),
                            &query,
                        )
                        .unwrap()
                    }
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
                        Some(if arm == 1 { 805 } else { 606 })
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
        assert_eq!(pages[1], pages[2], "full hybrid page and tokens must match");
        assert_visible_page_parity(pages[0].as_ref().unwrap(), pages[1].as_ref().unwrap());
    }
    let results: serde_json::Map<_, _> = ARMS.into_iter().zip(samples).map(|(name, raw)| {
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
    matched_roster(4096, 1);
}

#[test]
#[ignore = "test-only release diagnostic with a matched million-observation fixture"]
fn benchmark_matched_indexed_hybrid_and_batched_roster() {
    matched_roster(1_000_000, 6);
}
