//! Synthetic checks that D03 receives exact block/slot assignments from D02.

#![allow(dead_code)]

#[path = "../src/evidence_blocks.rs"]
mod evidence_blocks;
#[path = "../src/evidence_codec.rs"]
mod evidence_codec;

use evidence_blocks::{
    EvidenceOwner, EvidenceRecord, SCHEMA_FRAGMENT, archive_evidence_records_with_assignments_in,
    read_evidence_block_by_id_in,
};
use rusqlite::{Connection, TransactionBehavior};
use std::collections::BTreeMap;

fn owner(source: &str, session: Option<&str>, domain: &str) -> EvidenceOwner {
    EvidenceOwner::new(source, session.map(str::to_owned), domain).expect("valid synthetic owner")
}

#[test]
fn v2_d03_archive_assignments_preserve_shuffled_multisource_input_indices() {
    let connection = Connection::open_in_memory().expect("open synthetic database");
    connection
        .execute_batch(SCHEMA_FRAGMENT)
        .expect("install D02 evidence schema");
    let owner_b = owner("fixture.b", Some("session-b"), "domain-b");
    let owner_a = owner("fixture.a", Some("session-a"), "domain-a");
    let records = [
        EvidenceRecord::new(owner_b.clone(), 20, b"duplicate".to_vec()),
        EvidenceRecord::new(owner_a.clone(), 10, b"duplicate".to_vec()),
        EvidenceRecord::new(owner_b.clone(), 30, b"tail".to_vec()),
    ];

    let transaction = connection
        .unchecked_transaction()
        .expect("begin caller-owned transaction");
    let archived = archive_evidence_records_with_assignments_in(&transaction, &records, 100)
        .expect("archive shuffled records");
    assert_eq!(archived.report.archived_records, records.len());
    assert_eq!(archived.assignments.len(), records.len());

    let assignments: BTreeMap<usize, (i64, usize)> = archived
        .assignments
        .iter()
        .map(|assignment| {
            (
                assignment.input_index,
                (assignment.block_id, assignment.slot),
            )
        })
        .collect();
    assert_eq!(assignments.len(), records.len());
    assert_eq!(
        assignments.keys().copied().collect::<Vec<_>>(),
        vec![0, 1, 2]
    );

    let mut occupied_slots = std::collections::BTreeSet::new();
    for (input_index, record) in records.iter().enumerate() {
        let (block_id, slot) = assignments[&input_index];
        assert!(occupied_slots.insert((block_id, slot)));
        let block = read_evidence_block_by_id_in(&transaction, &record.owner, block_id)
            .expect("read exact assigned block");
        assert_eq!(
            block.records.get(slot),
            Some(&record.bytes),
            "input index maps to its exact encoded block slot"
        );
    }
    transaction.commit().expect("commit archive assignments");
}

#[test]
fn v2_d03_archive_assignments_keep_oversized_input_indices_on_hot_path() {
    let mut connection = Connection::open_in_memory().expect("open synthetic database");
    connection
        .execute_batch(SCHEMA_FRAGMENT)
        .expect("install D02 evidence schema");
    let owner = owner("fixture.large", Some("session-large"), "domain-large");
    let records = [
        EvidenceRecord::new(owner.clone(), 1, b"small".to_vec()),
        EvidenceRecord::new(
            owner.clone(),
            2,
            vec![0x5a; evidence_codec::MAX_RECORD_BYTES + 1],
        ),
        EvidenceRecord::new(owner, 3, b"small-again".to_vec()),
    ];
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin bounded archive transaction");
    let archived = archive_evidence_records_with_assignments_in(&transaction, &records, 100)
        .expect("archive bounded records");
    assert_eq!(archived.report.archived_records, 2);
    assert_eq!(archived.report.oversized.len(), 1);
    assert_eq!(archived.report.oversized[0].input_index, 1);
    assert_eq!(
        archived
            .assignments
            .iter()
            .map(|assignment| assignment.input_index)
            .collect::<Vec<_>>(),
        vec![0, 2]
    );
    transaction.commit().expect("commit bounded archive");
}
