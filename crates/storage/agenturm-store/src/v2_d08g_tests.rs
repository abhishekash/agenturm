use super::*;
use crate::v5_locator_index;
use agenturm_kernel::ExtensionId;

const ARCHIVE_GRANT_KINDS: [&str; 4] =
    ["usage", "trace_span", "metric_point", "trace_span_summary"];

fn memory_candidate(format: i64) -> CompactStore {
    CompactStore::initialize_connection(
        Connection::open_in_memory().expect("open in-memory compact candidate"),
        None,
        false,
        None,
        format,
    )
    .expect("initialize exact compact candidate")
}

fn insert_grant(candidate: &CompactStore, source_id: &str, kind: &str) -> rusqlite::Result<usize> {
    candidate.connection.execute(
        "INSERT INTO agenturm_content_grants
         (source_id, kind, source_fingerprint, epoch, nonce, enabled)
         VALUES (?1, ?2, zeroblob(32), 1, zeroblob(16), 1)",
        params![source_id, kind],
    )
}

fn metadata_scope(kind: crate::MetadataGrantKind) -> crate::MetadataGrantScope {
    crate::MetadataGrantScope::new(
        ExtensionId::parse("fixture.metadata").expect("valid metadata fixture source"),
        kind,
        [0x53; 32],
    )
}

#[test]
fn v5_widens_only_fresh_metadata_grants_and_v4_keeps_its_exact_shape() {
    let v4 = memory_candidate(FORMAT_V4);
    let v5 = memory_candidate(FORMAT_V5);
    assert_eq!(v4.format_contract_version, FORMAT_V4);
    assert_eq!(v5.format_contract_version, FORMAT_V5);
    assert_eq!(v4.available_capabilities(), v5.available_capabilities());
    assert_eq!(validate_candidate_shape(&v4.connection), Ok(FORMAT_V4));
    assert_eq!(validate_candidate_shape(&v5.connection), Ok(FORMAT_V5));
    let v4_index_count: i64 = v4
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema
             WHERE type='index' AND name='agenturm_v5_active_locators_by_owner_time'",
            [],
            |row| row.get(0),
        )
        .expect("count V4-only schema objects");
    let v5_index_count: i64 = v5
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema
             WHERE type='index' AND name='agenturm_v5_active_locators_by_owner_time'",
            [],
            |row| row.get(0),
        )
        .expect("count V5 ordered locator index");
    assert_eq!(v4_index_count, 0, "V4 DDL must remain unchanged");
    assert_eq!(v5_index_count, 1, "fresh V5 must include its ordered index");

    for (index, kind) in ARCHIVE_GRANT_KINDS.into_iter().enumerate() {
        assert!(
            insert_grant(&v4, &format!("v4-source-{index}"), kind).is_err(),
            "format v4 must reject newly approved grant {kind}"
        );
        assert!(
            insert_grant(&v5, &format!("v5-source-{index}"), kind).is_ok(),
            "format v5 must accept approved metadata grant {kind}"
        );
    }

    for (index, kind) in ["credit_usage", "reported_cost", "span_token_usage"]
        .into_iter()
        .enumerate()
    {
        assert!(
            insert_grant(&v5, &format!("v5-unsupported-{index}"), kind).is_err(),
            "format v5 must not admit unapproved usage variant {kind}"
        );
    }
    assert!(
        insert_grant(&v4, "v4-existing-source", "codex.user_text").is_ok(),
        "format v4 retains existing grant behavior"
    );
    assert!(
        insert_grant(&v5, "v5-existing-source", "codex.user_text").is_ok(),
        "format v5 retains existing grant behavior"
    );

    v4.check_integrity()
        .expect("unchanged v4 shape remains valid");
    v5.check_integrity().expect("fresh v5 shape remains valid");
    v5.connection
        .execute_batch("DROP INDEX agenturm_v5_active_locators_by_owner_time;")
        .expect("remove the V5 ordered locator index");
    assert!(
        validate_candidate_shape(&v5.connection).is_err(),
        "the unpublished G-only V5 intermediate without the locator index is not accepted"
    );
    v5_locator_index::install_fresh_schema(&v5.connection)
        .expect("restore the combined V5 locator contract");
    v5.connection
        .execute_batch(
            "DROP INDEX agenturm_v5_active_locators_by_owner_time;
             CREATE INDEX agenturm_v5_active_locators_by_owner_time
                 ON agenturm_v4_observation_locators(source_key, session_id);",
        )
        .expect("inject V5 index drift");
    assert!(
        validate_candidate_shape(&v5.connection).is_err(),
        "V5 inventory must reject a drifted ordered locator index"
    );
}

#[test]
fn additive_metadata_grant_api_refuses_v4_and_grants_revokes_v5_scopes() {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = PathBuf::from("/tmp/opencode").join(format!(
        "agenturm-v2-d08g-api-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("create metadata grant API test directory");
    let mut v4 =
        CompactStore::create_fresh_v4(root.join("v4.sqlite")).expect("create compact V4 fixture");
    let mut v5 =
        CompactStore::create_fresh_v5(root.join("v5.sqlite")).expect("create compact V5 fixture");
    let metadata_kinds = [
        crate::MetadataGrantKind::Usage,
        crate::MetadataGrantKind::TraceSpan,
        crate::MetadataGrantKind::MetricPoint,
        crate::MetadataGrantKind::TraceSpanSummary,
    ];

    for kind in metadata_kinds {
        let scope = metadata_scope(kind);
        assert!(
            v4.grant_evidence_metadata(&scope).is_err(),
            "V4 must refuse the additive metadata grant API for {kind:?}"
        );
        assert!(
            v4.revoke_evidence_metadata(&scope).is_err(),
            "V4 must refuse the additive metadata revoke API for {kind:?}"
        );

        // This verifies persistence and exact grant lifecycle only. The public
        // MetadataGrant is not currently consumed by HistoryCompactionGrant,
        // so this does not establish archive activation authority.
        let first = v5
            .grant_evidence_metadata(&scope)
            .expect("V5 accepts typed metadata grant");
        assert_eq!(first.scope(), &scope);
        assert_eq!(first.epoch(), 1);
        assert_eq!(
            v5.grant_evidence_metadata(&scope)
                .expect("repeated active grant is idempotent"),
            first
        );
        assert!(
            v5.revoke_evidence_metadata(&scope)
                .expect("V5 revokes exact metadata grant")
        );
        assert!(
            !v5.revoke_evidence_metadata(&scope)
                .expect("repeated V5 revoke is a no-op")
        );
        assert_eq!(
            v5.grant_evidence_metadata(&scope)
                .expect("reapproval creates a new grant epoch")
                .epoch(),
            2
        );
    }

    assert_eq!(validate_candidate_shape(&v4.connection), Ok(FORMAT_V4));
    assert_eq!(validate_candidate_shape(&v5.connection), Ok(FORMAT_V5));
    drop(v4);
    drop(v5);
    fs::remove_dir_all(root).expect("remove metadata grant API test directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn opening_a_v4_file_does_not_upgrade_it_to_v5() {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = PathBuf::from("/tmp/opencode").join(format!(
        "agenturm-v2-d08g-open-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("create fresh-v5 contract test directory");
    let v4_path = root.join("v4.sqlite");
    let v5_path = root.join("v5.sqlite");

    let v4 = CompactStore::create_fresh_v4(&v4_path).expect("create exact v4 file");
    assert_eq!(v4.format_contract_version, FORMAT_V4);
    drop(v4);
    let reopened_v4 = CompactStore::open_existing(&v4_path).expect("reopen exact v4 file");
    assert_eq!(reopened_v4.format_contract_version, FORMAT_V4);
    assert!(
        insert_grant(&reopened_v4, "v4-source", "trace_span").is_err(),
        "opening v4 must not widen its original grant CHECK"
    );
    drop(reopened_v4);

    let v5 = CompactStore::create_fresh_v5(&v5_path).expect("create fresh v5 file");
    assert_eq!(v5.format_contract_version, FORMAT_V5);
    assert!(insert_grant(&v5, "v5-source", "trace_span").is_ok());
    drop(v5);
    let reopened_v5 = CompactStore::open_existing(&v5_path).expect("reopen exact v5 file");
    assert_eq!(reopened_v5.format_contract_version, FORMAT_V5);
    drop(reopened_v5);

    fs::remove_dir_all(root).expect("remove fresh-v5 contract test directory");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn v5_admission_archive_exact_read_and_integrity_round_trip() {
    use crate::v2_receipts::AdmissionOutcome;
    use crate::{
        ContentGrantScope, ContentKind, ObservationIdentity, ObservationKind, StoredObservation,
        StoredScope,
    };
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = PathBuf::from("/tmp/opencode").join(format!(
        "agenturm-v2-d08g-v5-archive-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("create private V5 archive test directory");
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
        .expect("restrict V5 archive test directory mode");
    let database = root.join("v5.sqlite");
    let mut compact =
        CompactStore::create_fresh_v5(&database).expect("create fresh documented V5 store");
    let make_observation = |revision, observed_at_unix_ns| StoredObservation {
        event_id: "fixture.event".to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some("fixture.session".to_owned()),
            worker_id: Some("fixture.worker".to_owned()),
            turn_id: Some("fixture.turn".to_owned()),
            operation_id: Some("fixture.operation".to_owned()),
        },
        observed_at_unix_ns,
        kind: ObservationKind::Activity {
            category: "fixture".to_owned(),
        },
    };
    let first = ObservationBatch::new_deterministic(
        "fixture.d03",
        None,
        "cursor-1",
        vec![make_observation(1, 10)],
    )
    .expect("build first admitted V5 event");
    let first_sequence = match compact.admit_batch(&first).expect("admit first V5 event") {
        AdmissionOutcome::Committed { sequence, .. } => sequence.get() as u64,
        AdmissionOutcome::Replay { .. } => panic!("fresh V5 fixture must admit new event"),
    };
    let correction = ObservationBatch::new_deterministic(
        "fixture.d03",
        Some("cursor-1".to_owned()),
        "cursor-2",
        vec![make_observation(2, 20)],
    )
    .expect("build V5 correction");
    let correction_sequence = match compact
        .admit_batch(&correction)
        .expect("admit V5 correction")
    {
        AdmissionOutcome::Committed { sequence, .. } => sequence.get() as u64,
        AdmissionOutcome::Replay { .. } => panic!("fresh V5 correction must be admitted"),
    };
    let source_key = crate::v2_identity::lookup_source(&compact.connection, "fixture.d03")
        .expect("resolve fixture source")
        .expect("source key was admitted")
        .sql_value();
    let transaction = compact
        .connection
        .unchecked_transaction()
        .expect("begin pinned exact revision reads");
    let prior = crate::evidence_locator::latest_locator_in(
        &transaction,
        source_key,
        Some("fixture.session"),
        "fixture.event",
        first_sequence,
        Some("fixture.worker"),
        Some("fixture.turn"),
    )
    .expect("resolve prior V5 receipt watermark")
    .expect("revision one is visible at first receipt");
    let current = crate::evidence_locator::latest_locator_in(
        &transaction,
        source_key,
        Some("fixture.session"),
        "fixture.event",
        correction_sequence,
        Some("fixture.worker"),
        Some("fixture.turn"),
    )
    .expect("resolve correction V5 receipt watermark")
    .expect("revision two is visible at correction receipt");
    assert_eq!(prior.revision, 1);
    assert_eq!(current.revision, 2);
    transaction
        .commit()
        .expect("finish pinned V5 exact revision reads");
    let scope = ContentGrantScope::new(
        ExtensionId::parse("fixture.d03").expect("valid synthetic source"),
        ContentKind::CodexUserText,
        [0x35; 32],
    );
    let grant = compact
        .grant_evidence_content(&scope)
        .expect("grant exact V5 source content");
    let mut access_domain = String::new();
    for byte in grant.binding_fingerprint() {
        access_domain.push_str(&format!("{byte:02x}"));
    }
    let owner = EvidenceOwner::new(
        "fixture.d03",
        Some("fixture.session".to_owned()),
        access_domain,
    )
    .expect("construct exact V5 evidence owner");
    let archived = compact
        .archive_v4_evidence_records(
            &scope,
            &grant,
            &[
                EvidenceArchiveInputV4 {
                    owner: owner.clone(),
                    locator: prior,
                    payload: b"prior exact V5 evidence payload".to_vec(),
                },
                EvidenceArchiveInputV4 {
                    owner: owner.clone(),
                    locator: current,
                    payload: b"exact V5 evidence payload".to_vec(),
                },
            ],
            30,
        )
        .expect("archive V5 payloads and update their exact locators");
    assert_eq!(archived.archived_records, 2);
    let authorized_sessions = ["fixture.session".to_owned()].into_iter().collect();
    let prior_read = compact
        .read_archived_evidence_revision_v4(
            &scope,
            &grant,
            &owner,
            &authorized_sessions,
            "fixture.event",
            Some("fixture.worker"),
            Some("fixture.turn"),
            Some(agenturm_kernel::ReadSnapshot::from(first_sequence)),
        )
        .expect("read exact archived V5 revision at prior receipt");
    match prior_read {
        ExactEvidenceReadV4::Archived(envelope) => {
            assert_eq!(envelope.revision, 1);
            assert_eq!(envelope.payload, b"prior exact V5 evidence payload");
        }
        ExactEvidenceReadV4::Unavailable | ExactEvidenceReadV4::Stale => {
            panic!("prior receipt watermark must resolve archived V5 revision one")
        }
    }
    let read = compact
        .read_archived_evidence_revision_v4(
            &scope,
            &grant,
            &owner,
            &authorized_sessions,
            "fixture.event",
            Some("fixture.worker"),
            Some("fixture.turn"),
            Some(agenturm_kernel::ReadSnapshot::from(correction_sequence)),
        )
        .expect("read exact archived V5 revision");
    match read {
        ExactEvidenceReadV4::Archived(envelope) => {
            assert_eq!(envelope.revision, 2);
            assert_eq!(envelope.payload, b"exact V5 evidence payload");
        }
        ExactEvidenceReadV4::Unavailable | ExactEvidenceReadV4::Stale => {
            panic!("latest admitted revision should resolve to archived V5 evidence")
        }
    }
    compact
        .check_integrity()
        .expect("archived V5 data passes schema, structural and logical integrity");

    let exact_block: (i64, Vec<u8>) = compact
        .connection
        .query_row(
            "SELECT block_id, frame FROM agenturm_evidence_blocks",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read exact V5 fixture block frame");
    let corrupt_frame: Vec<u8> = vec![0; exact_block.1.len()];
    compact
        .connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET frame = ?1 WHERE block_id = ?2",
            params![corrupt_frame, exact_block.0],
        )
        .expect("corrupt the archived V5 frame for integrity coverage");
    assert!(
        compact.check_integrity().is_err(),
        "V5 integrity must inspect archived frames instead of stopping at schema validation"
    );
    compact
        .connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET frame = ?1 WHERE block_id = ?2",
            params![exact_block.1, exact_block.0],
        )
        .expect("restore the exact V5 frame after corruption check");
    compact
        .check_integrity()
        .expect("restored archived V5 data passes integrity again");

    drop(compact);
    fs::remove_dir_all(&root).expect("remove V5 archive test directory");
}
