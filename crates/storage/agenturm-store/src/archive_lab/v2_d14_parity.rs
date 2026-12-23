//! D14 V1 / mixed-tier / restored V5 read parity tests.

use super::*;
use agenturm_kernel::{Observation, ObservationPosition, ObservationQuery};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

pub(super) struct Scratch {
    pub(super) root: PathBuf,
}

impl Scratch {
    pub(super) fn new(label: &str) -> Self {
        let sequence = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!(
            "agenturm-d14-{label}-{}-{sequence}",
            std::process::id()
        ));
        create_private_dir(&root).expect("create private parity scratch");
        Self { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Debug, Default)]
pub(super) struct WorkTotals {
    pub(super) block_reads: usize,
    pub(super) decoded_records: usize,
    pub(super) decoded_bytes: usize,
}

pub(super) fn collect_v1(
    store: &Store,
    source: &str,
    session: Option<&str>,
    limit: usize,
) -> Result<Vec<Observation>, String> {
    let mut pages = Vec::new();
    let mut before = None;
    let mut pinned = None;
    loop {
        let page = store
            .query_observations(&ObservationQuery {
                harness_id: Some(source.to_owned()),
                session_id: session.map(str::to_owned),
                before,
                snapshot_id: pinned,
                limit,
            })
            .map_err(|error| format!("V1 query {source}/{session:?}: {error}"))?;
        pinned = Some(page.snapshot_id);
        let older = page.older_position();
        let has_more = page.has_more;
        pages.push(page.observations);
        if !has_more {
            break;
        }
        before = Some(older.ok_or_else(|| "V1 page lacks older cursor".to_owned())?);
    }
    pages.reverse();
    Ok(pages.into_iter().flatten().collect())
}

fn collect_d05(
    connection: &Connection,
    source: &str,
    session: Option<&str>,
    owners: &[EvidenceOwner],
    latest_revision_only: bool,
    limit: usize,
) -> Result<(Vec<Observation>, WorkTotals), String> {
    let mut pages = Vec::new();
    let mut before: Option<ObservationPosition> = None;
    let mut pinned = None;
    let mut totals = WorkTotals::default();
    loop {
        let transaction = connection
            .unchecked_transaction()
            .map_err(|error| format!("open D05 parity transaction: {error}"))?;
        let (resolved_snapshot, history_watermark) =
            crate::v2_projections::resolve_snapshot(&transaction, None)
                .map_err(|error| format!("resolve D05 parity snapshot: {error:?}"))?;
        let snapshot_id = pinned.unwrap_or(resolved_snapshot);
        let query = TieredHistoryQuery {
            limit,
            snapshot_id: Some(snapshot_id),
            source_id: Some(source),
            session_id: session,
            turn_id: None,
            worker_filter: None,
            before: before.as_ref(),
            authorized_owners: owners,
            latest_revision_only,
            budgets: ReadBudgets {
                max_decoded_records: 4096,
                max_decoded_bytes: 16 * 1024 * 1024,
                max_block_reads: 64,
                max_candidate_keys: 4096,
                max_locator_work_units: Some(1_000_000),
                max_vm_steps: Some(10_000_000),
                max_pager_page_acquisitions: Some(10_000_000),
            },
        };
        let result = tiered_history::query_v5_in(
            &transaction,
            &query,
            ResolvedCompactSnapshot {
                snapshot_id,
                history_watermark,
            },
            |_| true,
        )
        .map_err(|error| format!("D05 parity query {source}/{session:?}: {error:?}"))?;
        transaction
            .commit()
            .map_err(|error| format!("commit D05 parity transaction: {error}"))?;
        if !matches!(result.coverage, Coverage::Complete) {
            return Err(format!(
                "D05 parity query {source}/{session:?} returned incomplete coverage"
            ));
        }
        totals.block_reads += result.work.block_reads;
        totals.decoded_records += result.work.decoded_records;
        totals.decoded_bytes += result.work.decoded_bytes;
        let page = result.page;
        pinned = Some(page.snapshot_id);
        let older = page.older_position();
        let has_more = page.has_more;
        pages.push(page.observations);
        if !has_more {
            break;
        }
        before = Some(older.ok_or_else(|| "D05 page lacks older cursor".to_owned())?);
    }
    pages.reverse();
    Ok((pages.into_iter().flatten().collect(), totals))
}

pub(super) fn latest_only(mut rows: Vec<Observation>) -> Vec<Observation> {
    let mut by_event = std::collections::BTreeMap::<(String, String), Observation>::new();
    for row in rows.drain(..) {
        let key = (row.harness_id.as_str().to_owned(), row.event_id.clone());
        let replace = by_event
            .get(&key)
            .is_none_or(|existing| row.revision > existing.revision);
        if replace {
            by_event.insert(key, row);
        }
    }
    let mut latest: Vec<Observation> = by_event.into_values().collect();
    latest.sort_by(|left, right| {
        (
            left.observed_at_unix_ns,
            left.harness_id.as_str(),
            left.event_id.as_str(),
            left.revision,
        )
            .cmp(&(
                right.observed_at_unix_ns,
                right.harness_id.as_str(),
                right.event_id.as_str(),
                right.revision,
            ))
    });
    latest
}

pub(super) fn assert_pages_equal(
    label: &str,
    expected: &[Observation],
    actual: &[Observation],
) -> Result<(), String> {
    if expected.len() != actual.len() {
        return Err(format!(
            "{label}: observation count mismatch V1={} D05={}",
            expected.len(),
            actual.len()
        ));
    }
    for (index, (left, right)) in expected.iter().zip(actual).enumerate() {
        if left != right {
            return Err(format!(
                "{label}: observation {index} mismatch V1={left:?} D05={right:?}"
            ));
        }
    }
    Ok(())
}

#[test]
fn v2_d14_parity_matches_v1_mixed_tiers_restored_and_denies_wrong_scope() {
    let scratch = Scratch::new("parity");
    let baseline_dir = scratch.root.join("baseline");
    let archive_dir = scratch.root.join("archive");
    let restored_dir = scratch.root.join("restored");
    create_private_dir(&baseline_dir).expect("baseline dir");
    create_private_dir(&archive_dir).expect("archive dir");
    create_private_dir(&restored_dir).expect("restored dir");
    let baseline_db = baseline_dir.join("history.sqlite");
    let archive_db = archive_dir.join("history.sqlite");
    let restored_db = restored_dir.join("history.sqlite");
    let mut baseline = Store::open_fresh_with_page_size(&baseline_db, 4096)
        .expect("open fresh V1 baseline for parity");
    let mut archive =
        CompactStore::create_fresh_v5(&archive_db).expect("create fresh V5 archive for parity");
    archive
        .diagnostic_connection()
        .execute(
            "INSERT INTO agenturm_store_meta(key,value) VALUES('read_incarnation','0123456789abcdef0123456789abcdef')",
            [],
        )
        .expect("install parity read incarnation");

    let profile = usage_profile("tiny").expect("tiny usage profile");
    let limits = UsageFixtureLimits {
        batch_rows: 64,
        page_rows: 16,
    };
    for fixture in profile.batches(limits) {
        ensure_committed_v1(
            baseline
                .commit_batch(&fixture.batch)
                .expect("admit tiny baseline batch"),
            "tiny parity baseline",
        )
        .expect("baseline admits once");
        let admitted = archive
            .admit_batch(&fixture.batch)
            .expect("admit tiny archive batch");
        assert!(matches!(admitted, AdmissionOutcome::Committed { .. }));
    }

    let mut grants = Vec::new();
    for source in SOURCE_IDS {
        let scope = MetadataGrantScope::new(
            ExtensionId::parse(source).expect("parity source id"),
            MetadataGrantKind::Usage,
            [0x51; 32],
        );
        let grant = archive
            .grant_evidence_metadata(&scope)
            .expect("grant parity metadata access");
        grants.push((source, grant));
    }

    // Compact all but the last session, leaving that session hot. The correction
    // session keeps its superseded revision hot while its latest revision is
    // archived, so reads traverse hot, archived, and mixed-tier paths.
    let per_source_sessions = profile.per_source_sessions();
    assert!(per_source_sessions >= 3);
    let mut writer = open_writer(&archive_db).expect("open parity compaction writer");
    for (_source, grant) in &grants {
        for index in 0..per_source_sessions - 1 {
            let session = profile.session_id(index);
            let authority = d08::metadata_grant_authority(&writer, grant, Some(session))
                .expect("derive parity compaction authority");
            let archived = compact_authority(&mut writer, &authority, "parity")
                .expect("compact parity session");
            assert!(archived > 0, "parity session compacted records");
        }
    }
    drop(writer);

    let counts = collect_counts(&archive).expect("collect parity tier counts");
    assert!(
        counts.archived_locators > 0,
        "parity archive has archived rows"
    );
    assert!(counts.hot_locators > 0, "parity archive keeps hot rows");

    let archive_connection = archive.diagnostic_connection();
    let mut owners = Vec::new();
    for index in 0..per_source_sessions {
        let session = profile.session_id(index);
        let (_, grant) = grants
            .iter()
            .find(|(source, _)| *source == SOURCE_IDS[0])
            .expect("source-a grant");
        let authority = d08::metadata_grant_authority(archive_connection, grant, Some(session))
            .expect("derive parity read owner authority");
        owners.push(d08::owner_for_grant(&authority));
    }

    let pagination_limit = 37usize;
    let v1_all_root = collect_v1(&baseline, SOURCE_IDS[0], None, pagination_limit)
        .expect("V1 all rows for source");
    let v1_latest_root = latest_only(v1_all_root.clone());
    assert!(
        v1_all_root.len() > v1_latest_root.len(),
        "baseline retains superseded revisions"
    );
    let (d05_all_root, _) = collect_d05(
        archive_connection,
        SOURCE_IDS[0],
        None,
        &owners,
        false,
        pagination_limit,
    )
    .expect("D05 all mixed-tier rows");
    assert_pages_equal("source-wide all revisions", &v1_all_root, &d05_all_root)
        .expect("mixed-tier full history matches V1");
    let (d05_latest_root, _) = collect_d05(
        archive_connection,
        SOURCE_IDS[0],
        None,
        &owners,
        true,
        pagination_limit,
    )
    .expect("D05 latest rows");
    assert_pages_equal(
        "source-wide latest revision",
        &v1_latest_root,
        &d05_latest_root,
    )
    .expect("mixed-tier latest revision matches V1 projection");

    // A fully archived session has no hot rows, so a wrong access domain is
    // denied before any evidence block decode.
    let archived_session = profile.session_id(1);
    let v1_archived_session = collect_v1(&baseline, SOURCE_IDS[0], Some(&archived_session), 29)
        .expect("V1 archived session rows");
    let archived_authority = d08::metadata_grant_authority(
        archive_connection,
        &grants[0].1,
        Some(archived_session.clone()),
    )
    .expect("derive archived session owner");
    let archived_owner = d08::owner_for_grant(&archived_authority);
    let (d05_archived_session, _) = collect_d05(
        archive_connection,
        SOURCE_IDS[0],
        Some(&archived_session),
        &[archived_owner],
        true,
        29,
    )
    .expect("D05 archived session rows");
    assert_pages_equal(
        "archived session latest",
        &latest_only(v1_archived_session),
        &d05_archived_session,
    )
    .expect("archived session matches V1 latest projection");

    let denied_owner = EvidenceOwner::new(
        SOURCE_IDS[0],
        Some(archived_session.clone()),
        "synthetic-wrong-access-domain",
    )
    .expect("construct denied owner");
    for latest in [false, true] {
        let (denied_rows, denied_work) = collect_d05(
            archive_connection,
            SOURCE_IDS[0],
            Some(&archived_session),
            std::slice::from_ref(&denied_owner),
            latest,
            29,
        )
        .expect("denied D05 read returns no observations");
        assert!(denied_rows.is_empty(), "denied scope must not decode rows");
        assert_eq!(
            denied_work.block_reads, 0,
            "denied scope must not read blocks"
        );
        assert_eq!(denied_work.decoded_records, 0);
        assert_eq!(denied_work.decoded_bytes, 0);
    }

    // Checkpoint, copy and reopen the sealed archive; restored pages must match
    // the pre-checkpoint mixed-tier reads exactly.
    d08::checkpoint_and_close(archive_connection);
    drop(archive);
    d08::copy_sqlite_family(&archive_db, &restored_db);
    d08::assert_quiescent_sqlite_copy(&restored_db);
    let restored =
        CompactStore::open_existing_disk(&restored_db).expect("reopen restored V5 archive");
    restored
        .check_integrity()
        .expect("restored archive passes integrity");
    let restored_connection = restored.diagnostic_connection();
    let (restored_all_root, _) = collect_d05(
        restored_connection,
        SOURCE_IDS[0],
        None,
        &owners,
        false,
        pagination_limit,
    )
    .expect("restored D05 all mixed-tier rows");
    assert_pages_equal("restored all revisions", &d05_all_root, &restored_all_root)
        .expect("restored full history matches live archive");
    let (restored_latest_root, _) = collect_d05(
        restored_connection,
        SOURCE_IDS[0],
        None,
        &owners,
        true,
        pagination_limit,
    )
    .expect("restored D05 latest rows");
    assert_pages_equal(
        "restored latest revision",
        &d05_latest_root,
        &restored_latest_root,
    )
    .expect("restored latest revision matches live archive");
    let restored_archived_owner = d08::owner_for_grant(
        &d08::metadata_grant_authority(
            restored_connection,
            &grants[0].1,
            Some(archived_session.clone()),
        )
        .expect("derive restored archived authority"),
    );
    let (restored_archived_session, _) = collect_d05(
        restored_connection,
        SOURCE_IDS[0],
        Some(&archived_session),
        &[restored_archived_owner],
        true,
        29,
    )
    .expect("restored archived session rows");
    assert_pages_equal(
        "restored archived session latest",
        &d05_archived_session,
        &restored_archived_session,
    )
    .expect("restored archived session matches live archive");
    let (restored_denied, restored_denied_work) = collect_d05(
        restored_connection,
        SOURCE_IDS[0],
        Some(&archived_session),
        &[denied_owner],
        true,
        29,
    )
    .expect("restored denied scope returns empty");
    assert!(restored_denied.is_empty());
    assert_eq!(restored_denied_work.block_reads, 0);
    assert_eq!(restored_denied_work.decoded_records, 0);
}

#[derive(Clone, Copy, Default)]
pub(super) struct CandidateFilter<'a> {
    pub(super) session: Option<&'a str>,
    pub(super) turn_id: Option<&'a str>,
    pub(super) worker_filter: Option<Option<&'a str>>,
    pub(super) latest_revision_only: bool,
    pub(super) limit: usize,
}

pub(super) fn collect_candidate(
    archive: &CandidateStore,
    source: &str,
    session: Option<&str>,
    owners: &[EvidenceOwner],
    latest_revision_only: bool,
    limit: usize,
) -> Result<(Vec<Observation>, WorkTotals), String> {
    collect_candidate_filtered(
        archive,
        source,
        owners,
        CandidateFilter {
            session,
            latest_revision_only,
            limit,
            ..CandidateFilter::default()
        },
    )
}

pub(super) fn collect_candidate_filtered(
    archive: &CandidateStore,
    source: &str,
    owners: &[EvidenceOwner],
    filter: CandidateFilter<'_>,
) -> Result<(Vec<Observation>, WorkTotals), String> {
    let snapshot = archive.snapshot().map_err(|error| error.to_string())?;
    let mut pages = Vec::new();
    let mut before: Option<ObservationPosition> = None;
    let mut totals = WorkTotals::default();
    loop {
        let query = RangeHistoryQuery {
            limit: filter.limit,
            snapshot_id: Some(snapshot.snapshot_id),
            source_id: Some(source),
            session_id: filter.session,
            turn_id: filter.turn_id,
            worker_filter: filter.worker_filter,
            before: before.as_ref(),
            authorized_owners: owners,
            latest_revision_only: filter.latest_revision_only,
            budgets: RangeReadBudgets::sparse(),
        };
        let result = archive
            .query_candidate_in(&query, snapshot.clone(), |_| true)
            .map_err(|error| {
                format!(
                    "candidate parity query {source}/{:?}: {error:?}",
                    filter.session
                )
            })?;
        if !matches!(result.coverage, RangeCoverage::Complete) {
            return Err(format!(
                "candidate parity query {source}/{:?} returned incomplete coverage",
                filter.session
            ));
        }
        totals.block_reads += result.work.block_reads;
        totals.decoded_records += result.work.decoded_records;
        totals.decoded_bytes += result.work.decoded_bytes;
        let page = result.page;
        let older = page.older_position();
        let has_more = page.has_more;
        pages.push(page.observations);
        if !has_more {
            break;
        }
        before = Some(older.ok_or_else(|| "candidate page lacks older cursor".to_owned())?);
    }
    pages.reverse();
    Ok((pages.into_iter().flatten().collect(), totals))
}

#[test]
fn v2_d14_parity_candidate_matches_v1_mixed_tiers_restored_and_denies_wrong_scope() {
    let scratch = Scratch::new("candidate-parity");
    let baseline_dir = scratch.root.join("baseline");
    let archive_dir = scratch.root.join("archive");
    let restored_dir = scratch.root.join("restored");
    create_private_dir(&baseline_dir).expect("baseline dir");
    create_private_dir(&archive_dir).expect("archive dir");
    create_private_dir(&restored_dir).expect("restored dir");
    let baseline_db = baseline_dir.join("history.sqlite");
    let archive_db = archive_dir.join("history.sqlite");
    let restored_db = restored_dir.join("history.sqlite");
    let mut baseline = Store::open_fresh_with_page_size(&baseline_db, 4096)
        .expect("open fresh V1 baseline for candidate parity");
    let mut archive =
        CandidateStore::create_fresh(&archive_db).expect("create fresh candidate for parity");

    let workload = workload_profile("tiny").expect("tiny usage workload profile");
    let WorkloadProfile::Usage(profile) = &workload else {
        panic!("tiny must be a usage workload profile");
    };
    let admitted = admit_candidate_fixture(&workload, "tiny", &mut baseline, &mut archive)
        .expect("admit tiny candidate parity fixture");
    assert_eq!(admitted.fixture_digest, profile.expected_digest);
    let grants = issue_candidate_grants(&workload, "tiny", &mut archive)
        .expect("issue tiny candidate grants for parity");
    let per_source_sessions = profile.per_source_sessions();
    assert!(per_source_sessions >= 3);

    // Archive every session except the last one of each source so reads traverse
    // archived blocks, hot rows, and mixed tiers while corrections preserve all
    // revisions.
    let mut archived_records = 0usize;
    for grant in &grants {
        let archived_sessions = &grant.sessions[..per_source_sessions - 1];
        let report = archive
            .compact_grant(&grant.handle, archived_sessions)
            .expect("compact candidate parity sessions");
        assert!(report.records_archived > 0);
        archived_records += report.records_archived;
    }
    assert!(archived_records > 0, "candidate parity archives records");
    archive
        .check_integrity()
        .expect("candidate parity archive passes integrity");

    let source_a_grant = grants
        .iter()
        .find(|grant| grant.handle.source_id == SOURCE_IDS[0])
        .expect("source-a candidate grant");
    let mut owners = Vec::new();
    for index in 0..per_source_sessions {
        let session = profile.session_id(index);
        owners.push(
            source_a_grant
                .owner(&archive, Some(session))
                .expect("derive source-a candidate owner"),
        );
    }

    let pagination_limit = 37usize;
    let v1_all_root = collect_v1(&baseline, SOURCE_IDS[0], None, pagination_limit)
        .expect("V1 all rows for candidate parity");
    let v1_latest_root = latest_only(v1_all_root.clone());
    assert!(
        v1_all_root.len() > v1_latest_root.len(),
        "baseline retains superseded revisions for candidate parity"
    );
    let (candidate_all_root, _) = collect_candidate(
        &archive,
        SOURCE_IDS[0],
        None,
        &owners,
        false,
        pagination_limit,
    )
    .expect("candidate all mixed-tier rows");
    assert_pages_equal(
        "candidate source-wide all revisions",
        &v1_all_root,
        &candidate_all_root,
    )
    .expect("candidate mixed-tier full history matches V1");
    let (candidate_latest_root, _) = collect_candidate(
        &archive,
        SOURCE_IDS[0],
        None,
        &owners,
        true,
        pagination_limit,
    )
    .expect("candidate latest rows");
    assert_pages_equal(
        "candidate source-wide latest revision",
        &v1_latest_root,
        &candidate_latest_root,
    )
    .expect("candidate mixed-tier latest revision matches V1 projection");

    let archived_session = profile.session_id(1);
    let v1_archived_session = collect_v1(&baseline, SOURCE_IDS[0], Some(&archived_session), 29)
        .expect("V1 archived session rows for candidate parity");
    let archived_owner = source_a_grant
        .owner(&archive, Some(archived_session.clone()))
        .expect("derive archived candidate session owner");
    let (candidate_archived_session, _) = collect_candidate(
        &archive,
        SOURCE_IDS[0],
        Some(&archived_session),
        std::slice::from_ref(&archived_owner),
        true,
        29,
    )
    .expect("candidate archived session rows");
    assert_pages_equal(
        "candidate archived session latest",
        &latest_only(v1_archived_session),
        &candidate_archived_session,
    )
    .expect("candidate archived session matches V1 latest projection");

    let denied_owner = EvidenceOwner::new(
        SOURCE_IDS[0],
        Some(archived_session.clone()),
        "synthetic-wrong-access-domain",
    )
    .expect("construct candidate denied owner");
    for latest in [false, true] {
        let denied_error = collect_candidate(
            &archive,
            SOURCE_IDS[0],
            Some(&archived_session),
            std::slice::from_ref(&denied_owner),
            latest,
            29,
        )
        .expect_err("denied candidate scope must be rejected before block reads");
        assert!(
            denied_error.contains("no persisted grant")
                || denied_error.contains("authorization denied"),
            "unexpected denied candidate error: {denied_error}"
        );
    }

    checkpoint_truncate(archive.diagnostic_connection(), "candidate parity sealed")
        .expect("checkpoint candidate parity archive");
    drop(archive);
    d08::copy_sqlite_family(&archive_db, &restored_db);
    d08::assert_quiescent_sqlite_copy(&restored_db);
    let restored = CandidateStore::open_existing(&restored_db)
        .expect("reopen restored candidate parity archive");
    restored
        .check_integrity()
        .expect("restored candidate archive passes integrity");
    let (restored_all_root, _) = collect_candidate(
        &restored,
        SOURCE_IDS[0],
        None,
        &owners,
        false,
        pagination_limit,
    )
    .expect("restored candidate all mixed-tier rows");
    assert_pages_equal(
        "candidate restored all revisions",
        &candidate_all_root,
        &restored_all_root,
    )
    .expect("restored candidate full history matches live archive");
    let (restored_latest_root, _) = collect_candidate(
        &restored,
        SOURCE_IDS[0],
        None,
        &owners,
        true,
        pagination_limit,
    )
    .expect("restored candidate latest rows");
    assert_pages_equal(
        "candidate restored latest revision",
        &candidate_latest_root,
        &restored_latest_root,
    )
    .expect("restored candidate latest revision matches live archive");
    let (restored_archived_session, _) = collect_candidate(
        &restored,
        SOURCE_IDS[0],
        Some(&archived_session),
        std::slice::from_ref(&archived_owner),
        true,
        29,
    )
    .expect("restored candidate archived session rows");
    assert_pages_equal(
        "candidate restored archived session latest",
        &candidate_archived_session,
        &restored_archived_session,
    )
    .expect("restored candidate archived session matches live archive");
    let restored_denied_error = collect_candidate(
        &restored,
        SOURCE_IDS[0],
        Some(&archived_session),
        &[denied_owner],
        true,
        29,
    )
    .expect_err("restored denied candidate scope must be rejected");
    assert!(
        restored_denied_error.contains("no persisted grant")
            || restored_denied_error.contains("authorization denied"),
        "unexpected restored denied candidate error: {restored_denied_error}"
    );
}

#[test]
fn v2_d14_parity_candidate_latest_revision_ignores_page_filter_and_timestamp_order() {
    let scratch = Scratch::new("candidate-latest-edge");
    let archive_dir = scratch.root.join("archive");
    create_private_dir(&archive_dir).expect("archive dir");
    let archive_db = archive_dir.join("history.sqlite");
    let mut archive =
        CandidateStore::create_fresh(&archive_db).expect("create fresh candidate edge archive");
    let source = "fixture.parity-edge";
    let session = "session-edge";
    let base = 1_700_000_000_000_000_000u64 + 35_035;
    struct EdgeRow<'a> {
        event_id: &'a str,
        revision: u32,
        observed_at_unix_ns: u64,
        worker_id: Option<&'a str>,
        turn_id: Option<&'a str>,
        tokens: u64,
    }
    let rows: [EdgeRow<'_>; 8] = [
        EdgeRow {
            event_id: "event-filtered",
            revision: 1,
            observed_at_unix_ns: base + 100,
            worker_id: Some("worker-b"),
            turn_id: None,
            tokens: 12,
        },
        EdgeRow {
            event_id: "event-filtered",
            revision: 0,
            observed_at_unix_ns: base + 100,
            worker_id: Some("worker-a"),
            turn_id: None,
            tokens: 10,
        },
        EdgeRow {
            event_id: "event-timestamp",
            revision: 1,
            observed_at_unix_ns: base + 10,
            worker_id: Some("worker-a"),
            turn_id: None,
            tokens: 21,
        },
        EdgeRow {
            event_id: "event-timestamp",
            revision: 0,
            observed_at_unix_ns: base + 200,
            worker_id: Some("worker-a"),
            turn_id: None,
            tokens: 20,
        },
        EdgeRow {
            event_id: "event-turn",
            revision: 1,
            observed_at_unix_ns: base + 100,
            worker_id: Some("worker-a"),
            turn_id: Some("turn-b"),
            tokens: 31,
        },
        EdgeRow {
            event_id: "event-turn",
            revision: 0,
            observed_at_unix_ns: base + 100,
            worker_id: Some("worker-a"),
            turn_id: Some("turn-a"),
            tokens: 30,
        },
        EdgeRow {
            event_id: "event-page",
            revision: 1,
            observed_at_unix_ns: base + 120,
            worker_id: Some("worker-a"),
            turn_id: None,
            tokens: 41,
        },
        EdgeRow {
            event_id: "event-page",
            revision: 0,
            observed_at_unix_ns: base + 120,
            worker_id: Some("worker-a"),
            turn_id: None,
            tokens: 40,
        },
    ];
    let observations: Vec<StoredObservation> = rows
        .iter()
        .map(|row| StoredObservation {
            event_id: row.event_id.to_owned(),
            revision: row.revision,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(session.to_owned()),
                worker_id: row.worker_id.map(str::to_owned),
                turn_id: row.turn_id.map(str::to_owned),
                operation_id: None,
            },
            observed_at_unix_ns: row.observed_at_unix_ns,
            kind: ObservationKind::Usage {
                input_tokens: Some(row.tokens),
                output_tokens: Some(1),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(row.tokens + 1),
            },
        })
        .collect();
    let batch = ObservationBatch::new_deterministic(
        source,
        None,
        "candidate-latest-edge-cursor",
        observations,
    )
    .expect("construct candidate edge batch");
    archive
        .admit_batch(&batch)
        .expect("admit candidate edge batch");
    let scope = MetadataGrantScope::new(
        ExtensionId::parse(source).expect("parse edge source"),
        MetadataGrantKind::Usage,
        [0x71; 32],
    );
    let handle = archive
        .persist_metadata_grant(&scope, 1, [0x72; 16])
        .expect("persist edge candidate grant");
    let grant = CandidateGrant {
        handle,
        sessions: vec![Some(session.to_owned())],
    };
    let owner = grant
        .owner(&archive, Some(session.to_owned()))
        .expect("derive edge candidate owner");
    let owners = std::slice::from_ref(&owner);
    archive
        .check_integrity()
        .expect("edge candidate passes integrity");

    let (latest_paged, _) = collect_candidate_filtered(
        &archive,
        source,
        owners,
        CandidateFilter {
            session: Some(session),
            latest_revision_only: true,
            limit: 1,
            ..CandidateFilter::default()
        },
    )
    .expect("candidate latest pages");
    let latest_pairs: Vec<(&str, u32)> = latest_paged
        .iter()
        .map(|row| (row.event_id.as_str(), row.revision))
        .collect();
    assert_eq!(
        latest_pairs,
        vec![
            ("event-timestamp", 1),
            ("event-filtered", 1),
            ("event-turn", 1),
            ("event-page", 1),
        ],
        "latest revision must be global per event across page, timestamp and filter boundaries"
    );

    let (worker_a_latest, _) = collect_candidate_filtered(
        &archive,
        source,
        owners,
        CandidateFilter {
            session: Some(session),
            worker_filter: Some(Some("worker-a")),
            latest_revision_only: true,
            limit: 1,
            ..CandidateFilter::default()
        },
    )
    .expect("candidate worker-a latest pages");
    let worker_a_pairs: Vec<(&str, u32)> = worker_a_latest
        .iter()
        .map(|row| (row.event_id.as_str(), row.revision))
        .collect();
    assert_eq!(
        worker_a_pairs,
        vec![("event-timestamp", 1), ("event-turn", 1), ("event-page", 1)],
        "a newer revision hidden by worker filter must suppress the older matching revision"
    );

    let (worker_b_latest, _) = collect_candidate_filtered(
        &archive,
        source,
        owners,
        CandidateFilter {
            session: Some(session),
            worker_filter: Some(Some("worker-b")),
            latest_revision_only: true,
            limit: 1,
            ..CandidateFilter::default()
        },
    )
    .expect("candidate worker-b latest pages");
    let worker_b_pairs: Vec<(&str, u32)> = worker_b_latest
        .iter()
        .map(|row| (row.event_id.as_str(), row.revision))
        .collect();
    assert_eq!(worker_b_pairs, vec![("event-filtered", 1)]);

    let (turn_a_latest, _) = collect_candidate_filtered(
        &archive,
        source,
        owners,
        CandidateFilter {
            session: Some(session),
            turn_id: Some("turn-a"),
            latest_revision_only: true,
            limit: 1,
            ..CandidateFilter::default()
        },
    )
    .expect("candidate turn-a latest pages");
    assert!(
        turn_a_latest.is_empty(),
        "newer revision hidden by turn filter must suppress matching older revision"
    );

    let (turn_a_all, _) = collect_candidate_filtered(
        &archive,
        source,
        owners,
        CandidateFilter {
            session: Some(session),
            turn_id: Some("turn-a"),
            latest_revision_only: false,
            limit: 7,
            ..CandidateFilter::default()
        },
    )
    .expect("candidate turn-a all pages");
    assert_eq!(turn_a_all.len(), 1);
    assert_eq!(turn_a_all[0].event_id, "event-turn");
    assert_eq!(turn_a_all[0].revision, 0);
}
