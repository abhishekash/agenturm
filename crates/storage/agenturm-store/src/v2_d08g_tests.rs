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
