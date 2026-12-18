//! Physical compaction qualification against the A03 logical-equivalence oracle.

#[allow(dead_code)]
#[path = "v2_equivalence/oracle.rs"]
mod oracle;

#[allow(dead_code)]
#[path = "v2_equivalence/fixture.rs"]
mod fixture;

use agenturm_kernel::ObservationQuery;
use agenturm_store::Store;
use agenturm_store::physical_compaction::{COMPACTION_SCHEMA, CompactionStatus, compact_database};
use rusqlite::{Connection, OpenFlags};

fn pragma_i64(db: &std::path::Path, pragma: &str) -> i64 {
    let connection = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    connection
        .pragma_query_value(None, pragma, |row| row.get(0))
        .unwrap()
}

fn add_free_pages(db: &std::path::Path) {
    let connection = Connection::open(db).unwrap();
    connection
        .execute_batch("PRAGMA journal_mode=WAL;")
        .unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('v2_b06_free_page_fixture', zeroblob(?1))",
            [2_i64 * 1024 * 1024],
        )
        .unwrap();
    connection
        .execute(
            "DELETE FROM agenturm_store_meta WHERE key = 'v2_b06_free_page_fixture'",
            [],
        )
        .unwrap();
    connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    drop(connection);
}

#[test]
fn v2_b06_reclaim() {
    let mut pair = fixture::StorePair::open("reclaim");
    let left_batches = pair.load_left(fixture::BoundaryMode::Coarse);
    let right_batches = pair.load_right(fixture::BoundaryMode::Fine);
    assert!(!left_batches.is_empty());
    assert!(!right_batches.is_empty());

    let left_root = pair.left_root.clone();
    let right_root = pair.right_root.clone();
    let left_db = left_root.join("history.sqlite");
    let right_db = right_root.join("history.sqlite");

    // Close both writers before touching one physical copy.
    let left_store = pair.left;
    let right_store = pair.right;
    drop(left_store);
    drop(right_store);

    let before_growth = std::fs::metadata(&left_db).unwrap().len();
    add_free_pages(&left_db);
    let before_compaction = std::fs::metadata(&left_db).unwrap().len();
    assert!(
        before_compaction > before_growth,
        "fixture must grow the main file with free pages: {before_growth} -> {before_compaction}"
    );
    let free_before = pragma_i64(&left_db, "freelist_count");
    assert!(free_before > 0, "fixture must retain free pages");

    let report = compact_database(&left_db, false);
    assert_eq!(
        report.status,
        CompactionStatus::Ok,
        "{}",
        report.reason.as_deref().unwrap_or("missing reason")
    );
    assert_eq!(report.schema, COMPACTION_SCHEMA);
    assert_eq!(report.owner_only_permissions, Some(true));
    assert_eq!(report.integrity_verified, Some(true));
    assert_eq!(report.logical_equivalence_verified, Some(true));
    assert_eq!(
        report.before.as_ref().unwrap().main_bytes,
        before_compaction
    );

    let after_compaction = std::fs::metadata(&left_db).unwrap().len();
    assert!(
        after_compaction < before_compaction,
        "free-page fixture must shrink: {before_compaction} -> {after_compaction}"
    );
    assert_eq!(report.after.as_ref().unwrap().main_bytes, after_compaction);
    assert!(report.reclaimed_bytes.unwrap() > 0);
    let free_after = pragma_i64(&left_db, "freelist_count");
    assert!(
        free_after < free_before,
        "compaction must reclaim free pages: {free_before} -> {free_after}"
    );

    // A03 logical comparison: compacted left must remain semantically equal
    // to the untouched right fixture across the bounded semantic surfaces.
    let left = Store::open_read_only(&left_db).unwrap();
    let right = Store::open_read_only(&right_db).unwrap();
    let mut normalization = oracle::Normalization::with_fixture_paths(
        left_root.to_string_lossy(),
        right_root.to_string_lossy(),
    );
    let left_snapshot = left
        .query_observations(&ObservationQuery::latest(1))
        .unwrap()
        .snapshot_id;
    let right_snapshot = right
        .query_observations(&ObservationQuery::latest(1))
        .unwrap()
        .snapshot_id;
    normalization
        .bind_snapshot_pair(left_snapshot, right_snapshot, "current")
        .unwrap();
    let plan = fixture::default_plan();
    let left_captures = oracle::capture_read_surfaces(
        &left,
        oracle::Side::Left,
        &normalization,
        left_snapshot,
        "current",
        &plan,
    )
    .expect("capture compacted semantic surfaces");
    let right_captures = oracle::capture_read_surfaces(
        &right,
        oracle::Side::Right,
        &normalization,
        right_snapshot,
        "current",
        &plan,
    )
    .expect("capture reference semantic surfaces");
    assert!(left_captures.len() > 32);
    oracle::compare_surfaces(&left_captures, &right_captures).unwrap_or_else(|mismatch| {
        panic!("compacted history diverged from A03 logical comparison: {mismatch}")
    });
}
