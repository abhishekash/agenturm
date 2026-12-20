//! Synthetic storage tests for source-scoped compressed evidence blocks.

#[path = "../src/evidence_blocks.rs"]
mod evidence_blocks;
#[path = "../src/evidence_codec.rs"]
mod evidence_codec;

use evidence_blocks::{
    EvidenceArchiveReport, EvidenceBlockError, EvidenceOwner, EvidenceRecord, MAX_LOOKUP_BLOCKS,
    SCHEMA_FRAGMENT, archive_evidence_records_in, evidence_size_accounting,
    read_evidence_blocks_in,
};
use evidence_codec::MAX_RECORD_BYTES;
use rusqlite::Connection;

fn database() -> Connection {
    let connection = Connection::open_in_memory().expect("open synthetic database");
    connection
        .execute_batch(SCHEMA_FRAGMENT)
        .expect("install isolated evidence schema");
    connection
}

fn owner(source: &str, session: Option<&str>, domain: &str) -> EvidenceOwner {
    EvidenceOwner::new(source, session.map(str::to_owned), domain).expect("valid synthetic owner")
}

fn record(owner: &EvidenceOwner, observed_at: u64, bytes: &[u8]) -> EvidenceRecord {
    EvidenceRecord::new(owner.clone(), observed_at, bytes.to_vec())
}

fn archive(connection: &mut Connection, records: &[EvidenceRecord]) -> EvidenceArchiveReport {
    let transaction = connection
        .transaction()
        .expect("begin synthetic archive transaction");
    let report = archive_evidence_records_in(&transaction, records, 900)
        .expect("archive synthetic evidence");
    transaction
        .commit()
        .expect("commit synthetic archive transaction");
    report
}

fn read_blocks(
    connection: &mut Connection,
    owner: &EvidenceOwner,
    limit: usize,
) -> Result<Vec<evidence_blocks::StoredEvidenceBlock>, EvidenceBlockError> {
    let transaction = connection
        .transaction()
        .expect("begin synthetic read transaction");
    let result = read_evidence_blocks_in(&transaction, owner, limit);
    transaction
        .commit()
        .expect("commit synthetic read transaction");
    result
}

#[test]
fn v2_d02_isolation_and_bounded_lookup() {
    let mut connection = database();
    let source_a_session_one = owner("synthetic.source-a", Some("session-1"), "review.private");
    let source_a_session_two = owner("synthetic.source-a", Some("session-2"), "review.private");
    let source_b_session_one = owner("synthetic.source-b", Some("session-1"), "review.private");
    let source_a_source_scope = owner("synthetic.source-a", None, "review.private");

    let report = archive(
        &mut connection,
        &[
            record(&source_a_session_one, 10, b"a-one-first"),
            record(&source_a_session_two, 20, b"a-two"),
            record(&source_b_session_one, 30, b"b-one"),
            record(&source_a_session_one, 40, b"a-one-second"),
            record(&source_a_source_scope, 50, b"a-source-only"),
        ],
    );
    assert_eq!(report.stored_blocks, 4);
    assert_eq!(report.archived_records, 5);
    assert!(report.oversized.is_empty());

    let a_one =
        read_blocks(&mut connection, &source_a_session_one, 8).expect("read exact source/session");
    assert_eq!(a_one.len(), 1);
    assert_eq!(
        a_one[0].records,
        vec![b"a-one-first".to_vec(), b"a-one-second".to_vec()]
    );
    assert!(
        read_blocks(&mut connection, &source_a_session_two, 8)
            .expect("read sibling session")
            .iter()
            .flat_map(|block| &block.records)
            .all(|record| record == b"a-two")
    );
    assert_eq!(
        read_blocks(&mut connection, &source_b_session_one, 8).expect("read sibling source")[0]
            .records,
        vec![b"b-one".to_vec()]
    );
    assert_eq!(
        read_blocks(&mut connection, &source_a_source_scope, 8).expect("read source-only scope")[0]
            .records,
        vec![b"a-source-only".to_vec()]
    );

    let absent = owner("synthetic.absent", Some("session-1"), "review.private");
    assert!(
        read_blocks(&mut connection, &absent, 8)
            .expect("read absent owner")
            .is_empty()
    );

    // A dense owner can have more blocks than any one read returns. The query
    // limits results before loading BLOBs and rejects caller-supplied unbounded
    // limits.
    let dense = owner("synthetic.dense", Some("session-dense"), "review.private");
    let dense_records: Vec<_> = (0..(MAX_LOOKUP_BLOCKS + 1) * 128 + 1)
        .map(|index| record(&dense, index as u64 + 100, b"small"))
        .collect();
    let report = archive(&mut connection, &dense_records);
    assert_eq!(report.stored_blocks, MAX_LOOKUP_BLOCKS + 2);
    assert_eq!(
        read_blocks(&mut connection, &dense, 2)
            .expect("bounded read")
            .len(),
        2
    );
    assert!(matches!(
        read_blocks(&mut connection, &dense, MAX_LOOKUP_BLOCKS + 1),
        Err(EvidenceBlockError::InvalidLookupLimit { .. })
    ));
    assert!(matches!(
        read_blocks(&mut connection, &dense, 0),
        Err(EvidenceBlockError::InvalidLookupLimit { .. })
    ));
}

#[test]
fn v2_d02_permission_is_scoped_to_exact_access_domain() {
    let mut connection = database();
    let granted = owner(
        "synthetic.granted-source",
        Some("session-1"),
        "grant:epoch-7",
    );
    let other_domain = owner(
        "synthetic.granted-source",
        Some("session-1"),
        "grant:epoch-8",
    );
    let other_session = owner(
        "synthetic.granted-source",
        Some("session-2"),
        "grant:epoch-7",
    );
    archive(
        &mut connection,
        &[
            record(&granted, 100, b"authorized-domain-record"),
            record(&other_domain, 101, b"other-domain-record"),
            record(&other_session, 102, b"other-session-record"),
        ],
    );

    let authorized =
        read_blocks(&mut connection, &granted, 8).expect("read caller's exact access domain");
    assert_eq!(authorized.len(), 1);
    assert_eq!(
        authorized[0].records,
        vec![b"authorized-domain-record".to_vec()]
    );
    assert_eq!(authorized[0].owner, granted);

    // Knowing a source and session does not make rows from another grant
    // domain visible in this exact-scope read.
    assert_eq!(
        read_blocks(&mut connection, &other_domain, 8).expect("read other exact domain")[0].records,
        vec![b"other-domain-record".to_vec()]
    );
    assert_eq!(
        read_blocks(&mut connection, &other_session, 8).expect("read other exact session")[0]
            .records,
        vec![b"other-session-record".to_vec()]
    );
    let no_matching_grant = owner(
        "synthetic.granted-source",
        Some("session-1"),
        "grant:revoked",
    );
    assert!(
        read_blocks(&mut connection, &no_matching_grant, 8)
            .expect("revoked/unmatched access domain")
            .is_empty()
    );
}

#[test]
fn v2_d02_headers_match_verified_frame_and_reject_tampering() {
    let mut connection = database();
    let scoped_owner = owner(
        "synthetic.header-source",
        Some("session-headers"),
        "private:42",
    );
    archive(
        &mut connection,
        &[
            record(&scoped_owner, 123, b"header-one"),
            record(&scoped_owner, 456, b"header-two"),
        ],
    );

    let blocks =
        read_blocks(&mut connection, &scoped_owner, 1).expect("read and verify block header");
    let block = &blocks[0];
    let frame = evidence_codec::encode_block(&[b"header-one".as_slice(), b"header-two".as_slice()])
        .expect("expected deterministic frame");
    let decoded = evidence_codec::decode_block(&frame).expect("decode expected frame");
    assert_eq!(block.owner, scoped_owner);
    assert_eq!(block.frame_version, decoded.frame_version);
    assert_eq!(block.codec_id, decoded.codec_id);
    assert_eq!(block.checksum, decoded.checksum);
    assert_eq!(block.record_count, 2);
    assert_eq!(block.uncompressed_len, decoded.uncompressed_len);
    assert_eq!(block.compressed_len, decoded.compressed_len);
    assert_eq!(block.first_observed_at_unix_ns, 123);
    assert_eq!(block.last_observed_at_unix_ns, 456);
    assert_eq!(block.archived_at_unix_ns, 900);
    assert_eq!(block.stored_frame_bytes, frame.len());
    assert_eq!(
        block.records,
        vec![b"header-one".to_vec(), b"header-two".to_vec()]
    );

    connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET checksum = zeroblob(32)
             WHERE block_id = ?1",
            [block.block_id],
        )
        .expect("tamper duplicated header checksum");
    assert!(matches!(
        read_blocks(&mut connection, &scoped_owner, 1),
        Err(EvidenceBlockError::CorruptStoredBlock(
            "SQLite header does not match verified frame"
        ))
    ));
}

#[test]
fn v2_d02_rejects_tampered_record_count_before_returning_records() {
    let mut connection = database();
    let scoped_owner = owner(
        "synthetic.header-count-source",
        Some("session-header-count"),
        "private:42",
    );
    archive(
        &mut connection,
        &[
            record(&scoped_owner, 123, b"count-one"),
            record(&scoped_owner, 456, b"count-two"),
        ],
    );

    connection
        .execute("UPDATE agenturm_evidence_blocks SET record_count = 1", [])
        .expect("tamper duplicated header record count");
    assert!(matches!(
        read_blocks(&mut connection, &scoped_owner, 1),
        Err(EvidenceBlockError::CorruptStoredBlock(
            "SQLite header does not match verified frame"
        ))
    ));
}

#[test]
fn v2_d02_rejects_tampered_first_timestamp_before_returning_records() {
    let mut connection = database();
    let scoped_owner = owner(
        "synthetic.header-first-time-source",
        Some("session-header-first-time"),
        "private:42",
    );
    archive(
        &mut connection,
        &[
            record(&scoped_owner, 123, b"time-one"),
            record(&scoped_owner, 456, b"time-two"),
        ],
    );

    connection
        .execute(
            "UPDATE agenturm_evidence_blocks
             SET first_observed_at_unix_ns = 124",
            [],
        )
        .expect("tamper first observation timestamp");
    assert!(matches!(
        read_blocks(&mut connection, &scoped_owner, 1),
        Err(EvidenceBlockError::CorruptStoredBlock(
            "SQLite metadata digest does not match owner, time range, and frame"
        ))
    ));
}

#[test]
fn v2_d02_rejects_tampered_last_timestamp_before_returning_records() {
    let mut connection = database();
    let scoped_owner = owner(
        "synthetic.header-last-time-source",
        Some("session-header-last-time"),
        "private:42",
    );
    archive(
        &mut connection,
        &[
            record(&scoped_owner, 123, b"time-one"),
            record(&scoped_owner, 456, b"time-two"),
        ],
    );

    connection
        .execute(
            "UPDATE agenturm_evidence_blocks
             SET last_observed_at_unix_ns = 455",
            [],
        )
        .expect("tamper last observation timestamp");
    assert!(matches!(
        read_blocks(&mut connection, &scoped_owner, 1),
        Err(EvidenceBlockError::CorruptStoredBlock(
            "SQLite metadata digest does not match owner, time range, and frame"
        ))
    ));
}

#[test]
fn v2_d02_rejects_oversized_header_blobs_without_loading_them() {
    let mut connection = database();
    let scoped_owner = owner(
        "synthetic.header-bomb-source",
        Some("session-header-bomb"),
        "private:42",
    );
    archive(
        &mut connection,
        &[record(&scoped_owner, 123, b"bounded-header")],
    );
    connection
        .execute_batch("PRAGMA ignore_check_constraints = ON;")
        .expect("allow malformed synthetic row for corruption test");
    connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET checksum = zeroblob(1048576)",
            [],
        )
        .expect("install oversized malformed synthetic checksum");
    assert!(matches!(
        read_blocks(&mut connection, &scoped_owner, 1),
        Err(EvidenceBlockError::CorruptStoredBlock(
            "SQLite header does not match verified frame"
        ))
    ));
}

#[test]
fn v2_d02_transaction_rolls_back_all_owner_groups_on_write_failure() {
    let mut connection = database();
    let first = owner("a.synthetic.source", Some("session-a"), "archive:private");
    let rejected = owner("z.synthetic.source", Some("session-z"), "archive:private");
    connection
        .execute_batch(
            "CREATE TRIGGER reject_second_group
             BEFORE INSERT ON agenturm_evidence_blocks
             WHEN NEW.source_id = 'z.synthetic.source'
             BEGIN
                 SELECT RAISE(ABORT, 'synthetic write failure');
             END;",
        )
        .expect("install synthetic failure trigger");

    let transaction = connection
        .transaction()
        .expect("begin synthetic archive transaction");
    let result = archive_evidence_records_in(
        &transaction,
        &[
            record(&first, 1, b"first owner would be inserted"),
            record(&rejected, 2, b"second owner triggers rollback"),
        ],
        3,
    );
    assert!(matches!(result, Err(EvidenceBlockError::Sqlite(_))));
    transaction
        .rollback()
        .expect("roll back failed synthetic archive transaction");
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM agenturm_evidence_blocks", [], |row| {
            row.get(0)
        })
        .expect("count after rollback");
    assert_eq!(count, 0, "earlier owner insert must roll back too");
}

#[test]
fn v2_d02_size_accounting_uses_actual_stored_blob_lengths() {
    let mut connection = database();
    let scoped_owner = owner("synthetic.size-source", None, "archive:private");
    let report = archive(
        &mut connection,
        &[
            record(
                &scoped_owner,
                10,
                b"repeated evidence payload ".repeat(120).as_slice(),
            ),
            record(&scoped_owner, 20, b"small record"),
        ],
    );
    assert_eq!(report.archived_records, 2);
    let accounting = evidence_size_accounting(&connection, &scoped_owner).expect("size accounting");
    let (actual_count, actual_records, actual_uncompressed, actual_blob_bytes): (
        i64,
        i64,
        i64,
        i64,
    ) = connection
        .query_row(
            "SELECT COUNT(*), SUM(record_count), SUM(uncompressed_len), SUM(length(frame))
                 FROM agenturm_evidence_blocks
                 WHERE source_id = ?1 AND session_id IS NULL AND access_domain = ?2",
            (scoped_owner.source_id(), scoped_owner.access_domain()),
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("independent SQLite accounting");
    assert_eq!(accounting.block_count, actual_count as u64);
    assert_eq!(accounting.record_count, actual_records as u64);
    assert_eq!(accounting.uncompressed_bytes, actual_uncompressed as u64);
    assert_eq!(accounting.actual_stored_bytes, actual_blob_bytes as u64);
    assert!(accounting.actual_stored_bytes > 0);

    let blocks = read_blocks(&mut connection, &scoped_owner, 8).expect("read size test block");
    assert_eq!(blocks.len(), 1);
    assert_eq!(
        blocks[0].stored_frame_bytes as u64,
        accounting.actual_stored_bytes
    );
    assert_eq!(
        blocks[0].stored_frame_bytes,
        evidence_codec::HEADER_BYTES + blocks[0].compressed_len
    );
}

#[test]
fn v2_d02_mixed_oversized_records_stay_on_hot_path_and_are_reported() {
    let mut connection = database();
    let scoped_owner = owner(
        "synthetic.oversized-mixed",
        Some("session-oversized"),
        "private",
    );
    let oversized = vec![b'x'; MAX_RECORD_BYTES + 1];
    let inputs = [
        record(&scoped_owner, 10, b"archive before oversized"),
        record(&scoped_owner, 20, &oversized),
        record(&scoped_owner, 30, b"archive after oversized"),
    ];

    let report = archive(&mut connection, &inputs);
    assert_eq!(report.stored_blocks, 1);
    assert_eq!(report.archived_records, 2);
    assert_eq!(report.oversized.len(), 1);
    assert_eq!(report.oversized[0].input_index, 1);
    assert_eq!(report.oversized[0].owner, scoped_owner);
    assert_eq!(report.oversized[0].bytes, MAX_RECORD_BYTES + 1);

    let blocks = read_blocks(&mut connection, &scoped_owner, 8).expect("read eligible records");
    assert_eq!(blocks.len(), 1);
    assert_eq!(
        blocks[0].records,
        vec![
            b"archive before oversized".to_vec(),
            b"archive after oversized".to_vec()
        ],
        "oversized input remains outside the archived block"
    );
    let accounting =
        evidence_size_accounting(&connection, &scoped_owner).expect("account eligible records");
    assert_eq!(accounting.block_count, 1);
    assert_eq!(accounting.record_count, 2);
    assert_eq!(
        accounting.uncompressed_bytes,
        (b"archive before oversized".len()
            + b"archive after oversized".len()
            + 2 * evidence_codec::RECORD_LEN_BYTES) as u64
    );
    assert_eq!(
        accounting.actual_stored_bytes,
        blocks[0].stored_frame_bytes as u64
    );
}

#[test]
fn v2_d02_all_oversized_records_are_reported_without_storage() {
    let mut connection = database();
    let scoped_owner = owner("synthetic.oversized-only", None, "private");
    let oversized = vec![b'y'; MAX_RECORD_BYTES + 1];
    let inputs = [
        record(&scoped_owner, 10, &oversized),
        record(&scoped_owner, 20, &oversized),
        record(&scoped_owner, 30, &oversized),
    ];

    let report = archive(&mut connection, &inputs);
    assert_eq!(report.stored_blocks, 0);
    assert_eq!(report.archived_records, 0);
    assert_eq!(
        report
            .oversized
            .iter()
            .map(|record| record.input_index)
            .collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert!(
        report
            .oversized
            .iter()
            .all(|record| record.owner == scoped_owner && record.bytes == MAX_RECORD_BYTES + 1)
    );

    assert!(
        read_blocks(&mut connection, &scoped_owner, 8)
            .expect("read empty archived scope")
            .is_empty()
    );
    assert_eq!(
        evidence_size_accounting(&connection, &scoped_owner).expect("account empty scope"),
        Default::default()
    );
}
