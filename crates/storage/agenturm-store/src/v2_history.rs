//! Compact core history readers for the opt-in Storage V2 candidate (C07).
//!
//! # Dispatch status
//!
//! Ordinary `Store` open paths validate schema-36 compact files through
//! `v2_candidate` and dispatch the core observation history methods below
//! once the explicit compact format is established. The functions remain
//! crate-private and never select the compact format for legacy schema stores.
//!
//! Every public-for-the-crate function accepts the same query, cursor, scope
//! and snapshot contract as the matching V1 `Store` history method. Each read
//! resolves the compact snapshot, authorizes/filters scopes, validates cursor
//! bytes and snapshot causality, selects at most `limit + 1` compact keys via
//! ordered compact indexes (lazy per-source merge for global or mixed-source
//! reads), truncates to the page limit and only then reverse-maps dictionary
//! identities and decodes C04 kind/state codes for the bounded page rows.
//!
//! # Bounds
//!
//! Page limits are validated (`1..=MAX_DURABLE_SNAPSHOT_OBSERVATIONS`; host
//! history `<= MAX_HOST_HISTORY_PAGE`) before snapshot resolution or SQL.
//! Identifier/cursor byte limits use the baseline validation rules before any
//! row read. Selection reads only compact key columns, never `kind_json`; the
//! latest bounded page truncates before hydration. Hydration selects
//! `length(CAST(kind_json AS BLOB))` alongside `kind_json` and rejects values
//! above `MAX_KIND_JSON_BYTES` before decoding the JSON payload; SQLite may
//! still read or materialize the selected `kind_json` column when it steps
//! that row, so this is a decode bound rather than a storage-read bound.
//! Source/session strings come only from the C02 identity dictionaries, and
//! invalid stored identities or kind/state code mismatches fail closed.
//!
//! # Ordering and cursor compatibility
//!
//! Rows are ordered newest-first by
//! `(observed_at_unix_ns, external source bytes, event_id bytes, revision)` and
//! reversed to chronological order within each returned page, matching
//! `ObservationPage`. Global/mixed-source pages use a lazy k-way merge over
//! per-source indexed seeks: one head seek per candidate source and at most
//! one successor seek per selected row. `ObservationPosition` keeps its exact
//! V1 fields and exclusive tuple semantics; equal-source cursors use the
//! `(time, event_id, revision)` row tuple, older/newer sources use inclusive
//! /strict time bounds exactly like `v2_indexes`. Source dictionary traversal
//! stays paged; explicit authorization scopes perform point lookups only for
//! allowed source IDs and never inspect unauthorized metadata.

#![allow(dead_code)]

use super::v2_admission::{self, AdmissionError};
use super::v2_identity;
use super::v2_indexes;
use super::v2_kind;
use super::{
    MAX_EVENT_ID_BYTES, MAX_HOST_HISTORY_PAGE, MAX_SESSION_KEY_BYTES, MAX_SOURCE_ID_BYTES, Result,
    StoreError, StoredObservation, validate_identifier,
};
use crate::CompactContentGrant;
use crate::content_grant::ContentGrantScope;
use crate::evidence_blocks::EvidenceOwner;
use crate::tiered_history::{
    self, Coverage, ReadBudgets, ResolvedCompactSnapshot, TieredHistoryQuery,
};
use agenturm_kernel::{
    ExtensionId, MAX_DURABLE_SNAPSHOT_OBSERVATIONS, Observation as KernelObservation,
    ObservationIdentity as KernelObservationIdentity, ObservationKind, ObservationPage,
    ObservationPosition, ObservationQuery, ObservationScope as KernelObservationScope,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::cmp::Ordering;
use std::collections::{BTreeSet, BinaryHeap};

#[cfg(test)]
thread_local! {
    static HYBRID_SESSION_INDEX_TEST_MODE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static HYBRID_SESSION_INDEX_TEST_WORK: std::cell::RefCell<HybridSessionIndexTestWork> =
        const { std::cell::RefCell::new(HybridSessionIndexTestWork::new()) };
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HybridSessionIndexTestWork {
    pub(crate) timestamp_group_seeks: usize,
    pub(crate) group_summary_lookups: usize,
    pub(crate) all_newer_groups_skipped: usize,
    pub(crate) sparse_rows_examined: usize,
    pub(crate) dense_rows_returned: usize,
}

#[cfg(test)]
impl HybridSessionIndexTestWork {
    const fn new() -> Self {
        Self {
            timestamp_group_seeks: 0,
            group_summary_lookups: 0,
            all_newer_groups_skipped: 0,
            sparse_rows_examined: 0,
            dense_rows_returned: 0,
        }
    }
}

/// Temporarily routes session-scoped C07 reads through the test-only hybrid
/// index. Production builds and the default candidate path never set this.
#[cfg(test)]
pub(crate) struct HybridSessionIndexTestGuard(bool);

#[cfg(test)]
impl Drop for HybridSessionIndexTestGuard {
    fn drop(&mut self) {
        HYBRID_SESSION_INDEX_TEST_MODE.with(|enabled| enabled.set(self.0));
    }
}

#[cfg(test)]
pub(crate) fn use_hybrid_session_index_for_test() -> HybridSessionIndexTestGuard {
    let previous = HYBRID_SESSION_INDEX_TEST_MODE.with(|enabled| enabled.replace(true));
    HybridSessionIndexTestGuard(previous)
}

#[cfg(test)]
pub(crate) fn reset_hybrid_session_index_test_work() {
    HYBRID_SESSION_INDEX_TEST_WORK
        .with(|work| *work.borrow_mut() = HybridSessionIndexTestWork::new());
}

#[cfg(test)]
pub(crate) fn hybrid_session_index_test_work() -> HybridSessionIndexTestWork {
    HYBRID_SESSION_INDEX_TEST_WORK.with(|work| *work.borrow())
}

/// Maximum serialized observation kind payload bytes accepted per row.
///
/// The largest lawful payload is a metric histogram with bounded explicit
/// buckets and histograms (under 64 KiB); 128 KiB leaves margin for every
/// lawful observation while rejecting corrupted oversized blobs before they
/// are deserialized into JSON (SQLite may still materialize the selected
/// column when stepping the hydration row).
pub(crate) const MAX_KIND_JSON_BYTES: usize = 128 * 1024;

const HOST_SOURCE_PREFIX: &[u8] = b"host.";
const EVENT_ID_MAX_BYTES: usize = MAX_EVENT_ID_BYTES;
/// Sibling owners are the source-scoped owner plus at most 255 sessions, the
/// same per-query fan-out bound used by the bounded V5 owner reader.
const MAX_GRANT_AUTHORIZED_OWNERS: usize = 256;
/// Explicit per-page work bounds for grant-scoped ordinary V5 reads. These are
/// fail-closed resource limits for one page, not qualification ceilings.
const GRANT_V5_MAX_LOCATOR_WORK_UNITS: usize = 65_536;
const GRANT_V5_MAX_VM_STEPS: u64 = 8_000_000;
const GRANT_V5_MAX_PAGER_PAGE_ACQUISITIONS: u64 = 131_072;

/// Core history selection filters matching the V1 `query_history_in` options.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CoreOptions<'a> {
    pub(crate) turn_id: Option<&'a str>,
    pub(crate) worker_filter: Option<Option<&'a str>>,
    pub(crate) host_history: bool,
}

/// Bounded work counters observable by crate tests and future qualification.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HistoryReadWork {
    pub(crate) source_pages: usize,
    pub(crate) source_lookups: usize,
    pub(crate) source_metadata_rows: usize,
    pub(crate) session_lookups: usize,
    pub(crate) head_seeks: usize,
    pub(crate) next_seeks: usize,
    pub(crate) selection_rows_fetched: usize,
    pub(crate) decoded_rows: usize,
    pub(crate) returned_rows: usize,
    pub(crate) peak_open_streams: usize,
}

/// Compact observation equivalent of `Store::query_observations`.
pub(crate) fn query_observations(
    connection: &Connection,
    query: &ObservationQuery,
) -> Result<ObservationPage> {
    query_core(connection, query, CoreOptions::default(), None).map(|(page, _)| page)
}

/// Compact observation equivalent of `Store::query_observations_from_sources`.
pub(crate) fn query_observations_from_sources(
    connection: &Connection,
    query: &ObservationQuery,
    allowed_sources: &BTreeSet<ExtensionId>,
) -> Result<ObservationPage> {
    query_core(
        connection,
        query,
        CoreOptions::default(),
        Some(allowed_sources),
    )
    .map(|(page, _)| page)
}

/// Compact observation equivalent of `Store::query_host_history`.
pub(crate) fn query_host_history(
    connection: &Connection,
    query: &ObservationQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<ObservationPage> {
    validate_host_history(query)?;
    query_core(
        connection,
        query,
        CoreOptions {
            host_history: true,
            turn_id: None,
            worker_filter: None,
        },
        allowed_sources,
    )
    .map(|(page, _)| page)
}

fn validate_host_history(query: &ObservationQuery) -> Result<()> {
    if query.limit > MAX_HOST_HISTORY_PAGE
        || query.session_id.is_some()
        || query
            .harness_id
            .as_deref()
            .is_some_and(|id| !agenturm_kernel::is_host_source(id))
        || query.before.as_ref().is_some_and(|position| {
            !agenturm_kernel::is_host_source(position.harness_id.as_str())
                || query
                    .harness_id
                    .as_deref()
                    .is_some_and(|id| id != position.harness_id.as_str())
        })
    {
        return Err(StoreError::Invalid(
            "invalid host history scope or page limit",
        ));
    }
    Ok(())
}

/// Compact observation equivalent of `Store::query_turn_observations`.
pub(crate) fn query_turn_observations(
    connection: &Connection,
    query: &ObservationQuery,
    turn_id: &str,
) -> Result<ObservationPage> {
    query_core(
        connection,
        query,
        CoreOptions {
            turn_id: Some(turn_id),
            worker_filter: None,
            host_history: false,
        },
        None,
    )
    .map(|(page, _)| page)
}

/// Compact observation equivalent of `Store::query_worker_turn_observations`.
/// `None` explicitly selects rows whose worker identity is absent.
pub(crate) fn query_worker_turn_observations(
    connection: &Connection,
    query: &ObservationQuery,
    turn_id: &str,
    worker_id: Option<&str>,
) -> Result<ObservationPage> {
    query_core(
        connection,
        query,
        CoreOptions {
            turn_id: Some(turn_id),
            worker_filter: Some(worker_id),
            host_history: false,
        },
        None,
    )
    .map(|(page, _)| page)
}

/// Compact observation equivalent of `Store::query_worker_observations`.
/// `None` explicitly selects rows whose worker identity is absent across all
/// turns in the exact source/session scope.
pub(crate) fn query_worker_observations(
    connection: &Connection,
    query: &ObservationQuery,
    worker_id: Option<&str>,
) -> Result<ObservationPage> {
    if query.harness_id.is_none() || query.session_id.is_none() {
        return Err(StoreError::Invalid(
            "worker history requires a source and session",
        ));
    }
    query_core(
        connection,
        query,
        CoreOptions {
            turn_id: None,
            worker_filter: Some(worker_id),
            host_history: false,
        },
        None,
    )
    .map(|(page, _)| page)
}

/// Compact equivalent of the unbounded `Store::observations` projection.
/// Pages through the bounded snapshot reader so every individual SQL step
/// stays bounded, then returns rows in chronological order.
pub(crate) fn observations(connection: &Connection) -> Result<Vec<(String, StoredObservation)>> {
    with_read_fence(connection, |connection| {
        let mut pages = Vec::new();
        let mut snapshot = None;
        let mut before = None;
        loop {
            let page = v2_admission::query_compact_observations_at_snapshot(
                connection,
                snapshot,
                before.as_ref(),
                MAX_DURABLE_SNAPSHOT_OBSERVATIONS,
            )
            .map_err(map_admission_error)?;
            let snapshot_id = page.snapshot_id;
            snapshot = Some(snapshot_id);
            let Some((source_id, oldest)) = page.observations.first() else {
                break;
            };
            before = Some(ObservationPosition {
                observed_at_unix_ns: oldest.observed_at_unix_ns,
                harness_id: source_id.clone(),
                event_id: oldest.event_id.clone(),
                revision: oldest.revision,
                snapshot_id,
            });
            let has_more = page.has_more;
            pages.push(page.observations);
            if !has_more {
                break;
            }
        }
        pages.reverse();
        Ok(pages.into_iter().flatten().collect())
    })
}

/// Compact equivalent of `Store::source_cursor` with compact identity checks.
pub(crate) fn source_cursor(connection: &Connection, source_id: &str) -> Result<Option<String>> {
    v2_admission::compact_source_cursor(connection, source_id).map_err(map_admission_error)
}

/// Compact observation equivalent of `Store::query_observations` with an
/// explicit caller-presented content grant. Hot and archived rows in the
/// grant's exact source and authorized sessions are merged through the
/// bounded tiered reader inside one read fence.
pub(crate) fn query_observations_with_grant(
    connection: &Connection,
    query: &ObservationQuery,
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    authorized_sessions: &BTreeSet<String>,
    use_v5: bool,
) -> Result<ObservationPage> {
    query_grant_core(
        connection,
        query,
        CoreOptions::default(),
        None,
        scope,
        grant,
        authorized_sessions,
        use_v5,
    )
}

/// Grant-scoped equivalent of `query_observations_from_sources`.
pub(crate) fn query_observations_from_sources_with_grant(
    connection: &Connection,
    query: &ObservationQuery,
    allowed_sources: &BTreeSet<ExtensionId>,
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    authorized_sessions: &BTreeSet<String>,
    use_v5: bool,
) -> Result<ObservationPage> {
    query_grant_core(
        connection,
        query,
        CoreOptions::default(),
        Some(allowed_sources),
        scope,
        grant,
        authorized_sessions,
        use_v5,
    )
}

/// Grant-scoped equivalent of `query_host_history`.
pub(crate) fn query_host_history_with_grant(
    connection: &Connection,
    query: &ObservationQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    authorized_sessions: &BTreeSet<String>,
    use_v5: bool,
) -> Result<ObservationPage> {
    validate_host_history(query)?;
    query_grant_core(
        connection,
        query,
        CoreOptions {
            host_history: true,
            turn_id: None,
            worker_filter: None,
        },
        allowed_sources,
        scope,
        grant,
        authorized_sessions,
        use_v5,
    )
}

/// Grant-scoped equivalent of `query_turn_observations`.
pub(crate) fn query_turn_observations_with_grant(
    connection: &Connection,
    query: &ObservationQuery,
    turn_id: &str,
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    authorized_sessions: &BTreeSet<String>,
    use_v5: bool,
) -> Result<ObservationPage> {
    query_grant_core(
        connection,
        query,
        CoreOptions {
            turn_id: Some(turn_id),
            worker_filter: None,
            host_history: false,
        },
        None,
        scope,
        grant,
        authorized_sessions,
        use_v5,
    )
}

/// Grant-scoped equivalent of `query_worker_turn_observations`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn query_worker_turn_observations_with_grant(
    connection: &Connection,
    query: &ObservationQuery,
    turn_id: &str,
    worker_id: Option<&str>,
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    authorized_sessions: &BTreeSet<String>,
    use_v5: bool,
) -> Result<ObservationPage> {
    query_grant_core(
        connection,
        query,
        CoreOptions {
            turn_id: Some(turn_id),
            worker_filter: Some(worker_id),
            host_history: false,
        },
        None,
        scope,
        grant,
        authorized_sessions,
        use_v5,
    )
}

/// Grant-scoped equivalent of `query_worker_observations`.
pub(crate) fn query_worker_observations_with_grant(
    connection: &Connection,
    query: &ObservationQuery,
    worker_id: Option<&str>,
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    authorized_sessions: &BTreeSet<String>,
    use_v5: bool,
) -> Result<ObservationPage> {
    if query.harness_id.is_none() || query.session_id.is_none() {
        return Err(StoreError::Invalid(
            "worker history requires a source and session",
        ));
    }
    query_grant_core(
        connection,
        query,
        CoreOptions {
            turn_id: None,
            worker_filter: Some(worker_id),
            host_history: false,
        },
        None,
        scope,
        grant,
        authorized_sessions,
        use_v5,
    )
}

#[allow(clippy::too_many_arguments)]
fn query_grant_core(
    connection: &Connection,
    query: &ObservationQuery,
    options: CoreOptions<'_>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    authorized_sessions: &BTreeSet<String>,
    use_v5: bool,
) -> Result<ObservationPage> {
    validate_query(query, options)?;
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)
            .map_err(StoreError::Sqlite)?;
    // Verify the exact current grant inside the same writer fence as the
    // disclosure so revocation or rebinding is serialized against this read.
    crate::v2_projections::verify_content_grant(&transaction, scope, grant)?;
    let (snapshot_id, watermark) =
        v2_admission::resolve_compact_snapshot(&transaction, query.snapshot_id)
            .map_err(map_admission_error)?;
    let mut owners = grant_authorized_owners(scope, grant, authorized_sessions)?;
    if allowed_sources.is_some_and(|allowed| !allowed.contains(scope.source_id())) {
        owners.clear();
    }
    let page = if owners.is_empty() {
        ObservationPage {
            observations: Vec::new(),
            has_more: false,
            snapshot_id,
        }
    } else {
        let mut budgets = ReadBudgets::default();
        if use_v5 {
            budgets.max_locator_work_units = Some(GRANT_V5_MAX_LOCATOR_WORK_UNITS);
            budgets.max_vm_steps = Some(GRANT_V5_MAX_VM_STEPS);
            budgets.max_pager_page_acquisitions = Some(GRANT_V5_MAX_PAGER_PAGE_ACQUISITIONS);
        }
        let tiered_query = TieredHistoryQuery {
            limit: query.limit,
            snapshot_id: query.snapshot_id,
            source_id: query.harness_id.as_deref(),
            session_id: query.session_id.as_deref(),
            turn_id: options.turn_id,
            worker_filter: options.worker_filter,
            before: query.before.as_ref(),
            authorized_owners: &owners,
            latest_revision_only: false,
            budgets,
        };
        let resolved = ResolvedCompactSnapshot {
            snapshot_id,
            history_watermark: watermark,
        };
        let host_history = options.host_history;
        let project = |observation: &KernelObservation| -> bool {
            let source_is_host = source_starts_with_host_prefix(observation.harness_id.as_str());
            let is_host_sample = matches!(&observation.kind, ObservationKind::HostSample(_));
            if host_history {
                source_is_host && is_host_sample
            } else {
                !(source_is_host && is_host_sample)
            }
        };
        let result = if use_v5 {
            tiered_history::query_v5_in(&transaction, &tiered_query, resolved, project)
        } else {
            tiered_history::query_in(&transaction, &tiered_query, resolved, project)
        }
        .map_err(map_tiered_history_error)?;
        if result.page.observations.is_empty()
            && matches!(result.coverage, Coverage::Incomplete { .. })
        {
            return Err(StoreError::CompactStore(
                "authorized tiered history read could not complete within its bounds".into(),
            ));
        }
        result.page
    };
    crate::v2_projections::verify_content_grant(&transaction, scope, grant)?;
    transaction.commit().map_err(StoreError::Sqlite)?;
    Ok(page)
}

fn grant_authorized_owners(
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    authorized_sessions: &BTreeSet<String>,
) -> Result<Vec<EvidenceOwner>> {
    if authorized_sessions.len() + 1 > MAX_GRANT_AUTHORIZED_OWNERS {
        return Err(StoreError::Invalid(
            "authorized session count exceeds its bound",
        ));
    }
    let mut domain = String::with_capacity(64);
    for byte in grant.binding_fingerprint() {
        use std::fmt::Write as _;
        write!(&mut domain, "{byte:02x}").expect("writing to a String cannot fail");
    }
    let source_id = scope.source_id().as_str();
    let mut owners = Vec::with_capacity(authorized_sessions.len() + 1);
    owners.push(
        EvidenceOwner::new(source_id, None, domain.clone())
            .map_err(|error| StoreError::CompactStore(error.to_string()))?,
    );
    for session_id in authorized_sessions {
        owners.push(
            EvidenceOwner::new(source_id, Some(session_id.clone()), domain.clone())
                .map_err(|error| StoreError::CompactStore(error.to_string()))?,
        );
    }
    Ok(owners)
}

fn map_tiered_history_error(error: tiered_history::TieredHistoryError) -> StoreError {
    match error {
        tiered_history::TieredHistoryError::Invalid(message) => StoreError::Invalid(message),
        tiered_history::TieredHistoryError::Corrupt(message) => {
            StoreError::CompactStore(format!("corrupt tiered history: {message}"))
        }
        tiered_history::TieredHistoryError::Sqlite(error) => StoreError::Sqlite(error),
        tiered_history::TieredHistoryError::Serialization(error) => {
            StoreError::Serialization(error)
        }
        other => StoreError::CompactStore(other.to_string()),
    }
}

fn validate_query(query: &ObservationQuery, options: CoreOptions<'_>) -> Result<()> {
    if query.limit == 0 || query.limit > MAX_DURABLE_SNAPSHOT_OBSERVATIONS {
        return Err(StoreError::Invalid("observation page limit is invalid"));
    }
    if let Some(source_id) = &query.harness_id {
        validate_identifier(source_id, MAX_SOURCE_ID_BYTES, "harness ID")?;
        ExtensionId::parse(source_id.clone()).map_err(|_| StoreError::Invalid("harness ID"))?;
    }
    if let Some(session_id) = &query.session_id {
        validate_identifier(session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
    }
    if let Some(turn_id) = options.turn_id {
        if query.harness_id.is_none() || query.session_id.is_none() {
            return Err(StoreError::Invalid(
                "turn history requires a source and session",
            ));
        }
        validate_identifier(turn_id, MAX_SESSION_KEY_BYTES, "turn ID")?;
    }
    if let Some(Some(worker_id)) = options.worker_filter {
        validate_identifier(worker_id, MAX_SESSION_KEY_BYTES, "worker ID")?;
    }
    if let Some(before) = &query.before {
        validate_identifier(&before.harness_id, MAX_SOURCE_ID_BYTES, "harness ID")?;
        ExtensionId::parse(before.harness_id.clone())
            .map_err(|_| StoreError::Invalid("harness ID"))?;
        validate_identifier(&before.event_id, EVENT_ID_MAX_BYTES, "event ID")?;
        if before.observed_at_unix_ns > i64::MAX as u64 {
            return Err(StoreError::Invalid(
                "query timestamp exceeds SQLite INTEGER",
            ));
        }
        // A scoped history cursor must remain in the same source scope. The
        // broker and projected readers already reject cross-source cursor
        // reuse; the bare SQL tuple comparison must not silently rebase it.
        if query
            .harness_id
            .as_ref()
            .is_some_and(|source| source != &before.harness_id)
        {
            return Err(StoreError::Invalid("query cursor source does not match"));
        }
        if query.snapshot_id != Some(before.snapshot_id) {
            return Err(StoreError::Invalid("query cursor snapshot does not match"));
        }
    }
    Ok(())
}

fn map_admission_error(error: AdmissionError) -> StoreError {
    match error {
        AdmissionError::Invalid(message) => StoreError::Invalid(message),
        AdmissionError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        } => StoreError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        },
        AdmissionError::SnapshotReplaced => StoreError::SnapshotReplaced,
        AdmissionError::Sqlite(error) => StoreError::Sqlite(error),
        AdmissionError::Serialization(error) => StoreError::Serialization(error),
        AdmissionError::CorruptState(message) => StoreError::Invalid(message),
        _ => StoreError::Invalid("compact history read failed"),
    }
}

fn with_read_fence<T>(
    connection: &Connection,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    if connection.is_autocommit() {
        let transaction = connection.unchecked_transaction()?;
        let value = read(&transaction)?;
        transaction.commit()?;
        Ok(value)
    } else {
        read(connection)
    }
}

/// Runs one core history read inside a single read fence: snapshot resolution,
/// authorization/source selection, ordered key selection and bounded hydration
/// all observe one consistent SQLite snapshot.
fn query_core(
    connection: &Connection,
    query: &ObservationQuery,
    options: CoreOptions<'_>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<(ObservationPage, HistoryReadWork)> {
    validate_query(query, options)?;
    with_read_fence(connection, |connection| {
        query_core_in(connection, query, options, allowed_sources)
    })
}

fn query_core_in(
    connection: &Connection,
    query: &ObservationQuery,
    options: CoreOptions<'_>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<(ObservationPage, HistoryReadWork)> {
    let (snapshot_id, watermark) =
        v2_admission::resolve_compact_snapshot(connection, query.snapshot_id)
            .map_err(map_admission_error)?;
    let (selection, mut work) =
        select_page(connection, query, options, allowed_sources, watermark)?;
    work.returned_rows = selection.rows.len();
    let observations = hydrate_page(connection, watermark, &selection.rows, &mut work)?;
    Ok((
        ObservationPage {
            observations,
            has_more: selection.has_more,
            snapshot_id,
        },
        work,
    ))
}

#[derive(Clone)]
struct SourceStream {
    source_key: i64,
    source_id: String,
    session_key: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SelectedKey {
    source_key: i64,
    source_id: String,
    event_id: String,
    revision: u32,
    observed_at_unix_ns: u64,
}

struct SelectionResult {
    rows: Vec<SelectedKey>,
    has_more: bool,
}

impl SelectionResult {
    fn empty() -> Self {
        Self {
            rows: Vec::new(),
            has_more: false,
        }
    }
}

#[derive(Clone, Copy)]
enum CursorFilter<'a> {
    None,
    Before(&'a ObservationPosition),
    Tuple {
        observed_at: i64,
        event_id: &'a str,
        revision: i64,
    },
}

fn lookup_source_record(
    connection: &Connection,
    source_id: &str,
) -> Result<Option<(i64, Vec<u8>)>> {
    Ok(connection
        .query_row(
            "SELECT source_key, source_id FROM agenturm_v2_source_keys WHERE source_id = ?1",
            params![source_id.as_bytes()],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?)
}

fn lookup_session_key(
    connection: &Connection,
    source_key: i64,
    session_id: &str,
) -> Result<Option<i64>> {
    Ok(connection
        .query_row(
            "SELECT session_key FROM agenturm_v2_session_keys
             WHERE source_key = ?1 AND session_id = ?2",
            params![source_key, session_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?)
}

fn decode_stored_source(bytes: Vec<u8>) -> Result<String> {
    let source_id =
        String::from_utf8(bytes).map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
    v2_identity::validate_source_id(&source_id)
        .map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
    Ok(source_id)
}

fn read_source_dictionary_page(
    connection: &Connection,
    boundary: Option<&[u8]>,
    work: &mut HistoryReadWork,
) -> Result<Vec<(i64, Vec<u8>)>> {
    work.source_pages += 1;
    let limit = i64::try_from(v2_indexes::SOURCE_METADATA_PAGE_ROWS)
        .map_err(|_| StoreError::Invalid("source metadata page limit is invalid"))?;
    let rows = if let Some(boundary) = boundary {
        let mut statement = connection.prepare(v2_indexes::SOURCE_DICTIONARY_PAGE_SQL)?;
        let rows = statement.query_map(params![boundary, limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut statement = connection.prepare(v2_indexes::SOURCE_DICTIONARY_FIRST_PAGE_SQL)?;
        let rows = statement.query_map(params![limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    work.source_metadata_rows += rows.len();
    Ok(rows)
}

fn source_starts_with_host_prefix(source_id: &str) -> bool {
    source_id.as_bytes().starts_with(HOST_SOURCE_PREFIX)
}

fn build_stream_query(
    stream: &SourceStream,
    options: CoreOptions<'_>,
    watermark: i64,
    cursor: CursorFilter<'_>,
    limit: usize,
) -> Result<(String, Vec<Value>)> {
    let mut clauses = Vec::<String>::new();
    let mut bindings = Vec::<Value>::new();
    if let Some(session_key) = stream.session_key {
        clauses.push("o.session_key = ?".into());
        bindings.push(Value::Integer(session_key));
        clauses.push("o.source_key = ?".into());
        bindings.push(Value::Integer(stream.source_key));
    } else {
        clauses.push("o.source_key = ?".into());
        bindings.push(Value::Integer(stream.source_key));
    }
    clauses.push("o.history_sequence <= ?".into());
    bindings.push(Value::Integer(watermark));
    if options.host_history {
        clauses.push("o.kind_code = ?".into());
        bindings.push(Value::Integer(v2_kind::KIND_CODE_HOST_SAMPLE));
    } else if source_starts_with_host_prefix(&stream.source_id) {
        clauses.push("o.kind_code <> ?".into());
        bindings.push(Value::Integer(v2_kind::KIND_CODE_HOST_SAMPLE));
    }
    if let Some(turn_id) = options.turn_id {
        clauses.push("o.turn_id = ?".into());
        bindings.push(Value::Text(turn_id.to_owned()));
    }
    match options.worker_filter {
        Some(Some(worker_id)) => {
            clauses.push("o.worker_id = ?".into());
            bindings.push(Value::Text(worker_id.to_owned()));
        }
        Some(None) => clauses.push("o.worker_id IS NULL".into()),
        None => {}
    }
    match cursor {
        CursorFilter::None => {}
        CursorFilter::Before(before) => {
            let time = i64::try_from(before.observed_at_unix_ns)
                .map_err(|_| StoreError::Invalid("query timestamp exceeds SQLite INTEGER"))?;
            match stream
                .source_id
                .as_bytes()
                .cmp(before.harness_id.as_bytes())
            {
                Ordering::Equal => {
                    clauses
                        .push("(o.observed_at_unix_ns, o.event_id, o.revision) < (?, ?, ?)".into());
                    bindings.extend([
                        Value::Integer(time),
                        Value::Text(before.event_id.clone()),
                        Value::Integer(i64::from(before.revision)),
                    ]);
                }
                Ordering::Greater => {
                    clauses.push("o.observed_at_unix_ns < ?".into());
                    bindings.push(Value::Integer(time));
                }
                Ordering::Less => {
                    clauses.push("o.observed_at_unix_ns <= ?".into());
                    bindings.push(Value::Integer(time));
                }
            }
        }
        CursorFilter::Tuple {
            observed_at,
            event_id,
            revision,
        } => {
            clauses.push("(o.observed_at_unix_ns, o.event_id, o.revision) < (?, ?, ?)".into());
            bindings.extend([
                Value::Integer(observed_at),
                Value::Text(event_id.to_owned()),
                Value::Integer(revision),
            ]);
        }
    }
    let limit = i64::try_from(limit)
        .map_err(|_| StoreError::Invalid("observation page limit is invalid"))?;
    bindings.push(Value::Integer(limit));
    // A session stream has its own compact ordered index. Without an explicit
    // guard SQLite can prefer `agenturm_observations_by_source_time` for the
    // shared source predicate and walk every newer row in that source before
    // reaching a sparse session. The session index exists in every C05/C06
    // compact schema and matches the descending page order.
    let index_clause = if stream.session_key.is_some() {
        " INDEXED BY agenturm_observations_by_session"
    } else {
        ""
    };
    let sql = format!(
        "SELECT o.event_id, o.revision, o.observed_at_unix_ns
         FROM agenturm_observations AS o{index_clause}
         WHERE {}
         ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
         LIMIT ?",
        clauses.join(" AND ")
    );
    Ok((sql, bindings))
}

fn query_stream_rows(
    connection: &Connection,
    stream: &SourceStream,
    options: CoreOptions<'_>,
    watermark: i64,
    cursor: CursorFilter<'_>,
    limit: usize,
) -> Result<Vec<SelectedKey>> {
    #[cfg(test)]
    if stream.session_key.is_some() && HYBRID_SESSION_INDEX_TEST_MODE.with(std::cell::Cell::get) {
        return query_hybrid_session_rows(connection, stream, options, watermark, cursor, limit);
    }

    let (sql, bindings) = build_stream_query(stream, options, watermark, cursor, limit)?;
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map(params_from_iter(bindings.iter().cloned()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut selected = Vec::with_capacity(limit.min(4096));
    for row in rows {
        let (event_id, revision, observed_at) = row?;
        validate_identifier(&event_id, EVENT_ID_MAX_BYTES, "event ID")?;
        let revision = u32::try_from(revision)
            .map_err(|_| StoreError::Invalid("stored revision is invalid"))?;
        let observed_at_unix_ns = u64::try_from(observed_at)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        selected.push(SelectedKey {
            source_key: stream.source_key,
            source_id: stream.source_id.clone(),
            event_id,
            revision,
            observed_at_unix_ns,
        });
    }
    Ok(selected)
}

/// Reads one session stream through the C10 hybrid diagnostic.
///
/// The narrow session/time index identifies timestamp groups without walking
/// their members. Groups below the fixed threshold are fetched as bounded
/// runs and sorted by the exact row tuple in Rust. Promoted groups are read
/// from the partial full-order index; groups wholly newer than the pinned
/// watermark are skipped by their minimum history sequence.
#[cfg(test)]
fn query_hybrid_session_rows(
    connection: &Connection,
    stream: &SourceStream,
    options: CoreOptions<'_>,
    watermark: i64,
    cursor: CursorFilter<'_>,
    limit: usize,
) -> Result<Vec<SelectedKey>> {
    const SPARSE_GROUP_LIMIT: usize = 32;
    let session_key = stream.session_key.ok_or(StoreError::Invalid(
        "hybrid session stream has no session key",
    ))?;
    let cursor_time = match cursor {
        CursorFilter::None => None,
        CursorFilter::Tuple { observed_at, .. } => Some((observed_at, true)),
        CursorFilter::Before(before) => {
            let observed_at = i64::try_from(before.observed_at_unix_ns)
                .map_err(|_| StoreError::Invalid("query timestamp exceeds SQLite INTEGER"))?;
            Some((
                observed_at,
                stream.source_id.as_bytes() <= before.harness_id.as_bytes(),
            ))
        }
    };

    let mut selected = Vec::with_capacity(limit.min(4096));
    let mut previous_time: Option<i64> = None;
    while selected.len() < limit {
        let mut clauses = vec![
            "o.session_key = ?".to_owned(),
            "o.source_key = ?".to_owned(),
        ];
        let mut bindings = vec![
            Value::Integer(session_key),
            Value::Integer(stream.source_key),
        ];
        if let Some(previous_time) = previous_time {
            clauses.push("o.observed_at_unix_ns < ?".into());
            bindings.push(Value::Integer(previous_time));
        } else if let Some((observed_at, inclusive)) = cursor_time {
            clauses.push(if inclusive {
                "o.observed_at_unix_ns <= ?".into()
            } else {
                "o.observed_at_unix_ns < ?".into()
            });
            bindings.push(Value::Integer(observed_at));
        }
        let timestamp_sql = format!(
            "SELECT o.observed_at_unix_ns, dense.min_history_sequence
             FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_session
             LEFT JOIN agenturm_c10_dense_session_groups AS dense
               ON dense.session_key = o.session_key
              AND dense.observed_at_unix_ns = o.observed_at_unix_ns
             WHERE {}
             ORDER BY o.observed_at_unix_ns DESC LIMIT 1",
            clauses.join(" AND ")
        );
        HYBRID_SESSION_INDEX_TEST_WORK.with(|work| {
            work.borrow_mut().timestamp_group_seeks += 1;
        });
        let Some((observed_at, dense_min_sequence)) = connection
            .query_row(
                &timestamp_sql,
                params_from_iter(bindings.iter().cloned()),
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
            )
            .optional()?
        else {
            break;
        };
        previous_time = Some(observed_at);
        if dense_min_sequence.is_some() {
            HYBRID_SESSION_INDEX_TEST_WORK.with(|work| {
                work.borrow_mut().group_summary_lookups += 1;
            });
        }
        if dense_min_sequence.is_some_and(|minimum| minimum > watermark) {
            HYBRID_SESSION_INDEX_TEST_WORK.with(|work| {
                work.borrow_mut().all_newer_groups_skipped += 1;
            });
            continue;
        }

        let remaining = limit - selected.len();
        let mut group_rows = if dense_min_sequence.is_some() {
            query_hybrid_dense_group(
                connection,
                stream,
                options,
                watermark,
                cursor,
                observed_at,
                remaining,
            )?
        } else {
            query_hybrid_sparse_group(connection, stream, options, watermark, cursor, observed_at)?
        };
        if dense_min_sequence.is_none() && group_rows.len() >= SPARSE_GROUP_LIMIT {
            return Err(StoreError::Invalid(
                "hybrid sparse timestamp group was not promoted",
            ));
        }
        HYBRID_SESSION_INDEX_TEST_WORK.with(|work| {
            let mut work = work.borrow_mut();
            if dense_min_sequence.is_some() {
                work.dense_rows_returned += group_rows.len();
            } else {
                work.sparse_rows_examined += group_rows.len();
            }
        });
        group_rows.sort_by(|left, right| {
            right
                .event_id
                .as_bytes()
                .cmp(left.event_id.as_bytes())
                .then_with(|| right.revision.cmp(&left.revision))
        });
        selected.extend(group_rows.into_iter().take(remaining));
    }
    Ok(selected)
}

#[cfg(test)]
fn hybrid_group_filter_sql(
    stream: &SourceStream,
    options: CoreOptions<'_>,
    watermark: i64,
    cursor: CursorFilter<'_>,
    observed_at: i64,
    promoted: bool,
    limit: Option<usize>,
) -> Result<(String, Vec<Value>)> {
    let session_key = stream.session_key.ok_or(StoreError::Invalid(
        "hybrid session stream has no session key",
    ))?;
    let mut clauses = vec![
        "o.session_key = ?".to_owned(),
        "o.source_key = ?".to_owned(),
        "o.observed_at_unix_ns = ?".to_owned(),
        "o.history_sequence <= ?".to_owned(),
        if promoted {
            "o.c10_test_order_promoted = 1".to_owned()
        } else {
            "o.c10_test_order_promoted = 0".to_owned()
        },
    ];
    let mut bindings = vec![
        Value::Integer(session_key),
        Value::Integer(stream.source_key),
        Value::Integer(observed_at),
        Value::Integer(watermark),
    ];
    if options.host_history {
        clauses.push("o.kind_code = ?".into());
        bindings.push(Value::Integer(v2_kind::KIND_CODE_HOST_SAMPLE));
    } else if source_starts_with_host_prefix(&stream.source_id) {
        clauses.push("o.kind_code <> ?".into());
        bindings.push(Value::Integer(v2_kind::KIND_CODE_HOST_SAMPLE));
    }
    if let Some(turn_id) = options.turn_id {
        clauses.push("o.turn_id = ?".into());
        bindings.push(Value::Text(turn_id.to_owned()));
    }
    match options.worker_filter {
        Some(Some(worker_id)) => {
            clauses.push("o.worker_id = ?".into());
            bindings.push(Value::Text(worker_id.to_owned()));
        }
        Some(None) => clauses.push("o.worker_id IS NULL".into()),
        None => {}
    }
    match cursor {
        CursorFilter::None => {}
        CursorFilter::Before(before) => {
            let time = i64::try_from(before.observed_at_unix_ns)
                .map_err(|_| StoreError::Invalid("query timestamp exceeds SQLite INTEGER"))?;
            match stream
                .source_id
                .as_bytes()
                .cmp(before.harness_id.as_bytes())
            {
                Ordering::Equal => {
                    clauses
                        .push("(o.observed_at_unix_ns, o.event_id, o.revision) < (?, ?, ?)".into());
                    bindings.extend([
                        Value::Integer(time),
                        Value::Text(before.event_id.clone()),
                        Value::Integer(i64::from(before.revision)),
                    ]);
                }
                Ordering::Greater if observed_at >= time => clauses.push("0".into()),
                Ordering::Less if observed_at > time => clauses.push("0".into()),
                Ordering::Greater | Ordering::Less => {}
            }
        }
        CursorFilter::Tuple {
            observed_at: time,
            event_id,
            revision,
        } => {
            clauses.push("(o.observed_at_unix_ns, o.event_id, o.revision) < (?, ?, ?)".into());
            bindings.extend([
                Value::Integer(time),
                Value::Text(event_id.to_owned()),
                Value::Integer(revision),
            ]);
        }
    }
    let index_clause = if promoted {
        " INDEXED BY agenturm_observations_by_dense_session"
    } else {
        " INDEXED BY agenturm_observations_by_session"
    };
    let order = if promoted {
        " ORDER BY o.event_id DESC, o.revision DESC"
    } else {
        ""
    };
    let limit_clause = if let Some(limit) = limit {
        bindings.push(Value::Integer(i64::try_from(limit).map_err(|_| {
            StoreError::Invalid("observation page limit is invalid")
        })?));
        " LIMIT ?"
    } else {
        ""
    };
    Ok((
        format!(
            "SELECT o.event_id, o.revision, o.observed_at_unix_ns
             FROM agenturm_observations AS o{index_clause}
             WHERE {}{order}{limit_clause}",
            clauses.join(" AND ")
        ),
        bindings,
    ))
}

#[cfg(test)]
fn collect_hybrid_group_rows(
    connection: &Connection,
    stream: &SourceStream,
    sql: &str,
    bindings: &[Value],
) -> Result<Vec<SelectedKey>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map(params_from_iter(bindings.iter().cloned()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut selected = Vec::new();
    for row in rows {
        let (event_id, revision, observed_at) = row?;
        validate_identifier(&event_id, EVENT_ID_MAX_BYTES, "event ID")?;
        selected.push(SelectedKey {
            source_key: stream.source_key,
            source_id: stream.source_id.clone(),
            event_id,
            revision: u32::try_from(revision)
                .map_err(|_| StoreError::Invalid("stored revision is invalid"))?,
            observed_at_unix_ns: u64::try_from(observed_at)
                .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?,
        });
    }
    Ok(selected)
}

#[cfg(test)]
fn query_hybrid_dense_group(
    connection: &Connection,
    stream: &SourceStream,
    options: CoreOptions<'_>,
    watermark: i64,
    cursor: CursorFilter<'_>,
    observed_at: i64,
    limit: usize,
) -> Result<Vec<SelectedKey>> {
    let (sql, bindings) = hybrid_group_filter_sql(
        stream,
        options,
        watermark,
        cursor,
        observed_at,
        true,
        Some(limit),
    )?;
    collect_hybrid_group_rows(connection, stream, &sql, &bindings)
}

#[cfg(test)]
fn query_hybrid_sparse_group(
    connection: &Connection,
    stream: &SourceStream,
    options: CoreOptions<'_>,
    watermark: i64,
    cursor: CursorFilter<'_>,
    observed_at: i64,
) -> Result<Vec<SelectedKey>> {
    let (sql, bindings) = hybrid_group_filter_sql(
        stream,
        options,
        watermark,
        cursor,
        observed_at,
        false,
        Some(32),
    )?;
    collect_hybrid_group_rows(connection, stream, &sql, &bindings)
}

fn select_page(
    connection: &Connection,
    query: &ObservationQuery,
    options: CoreOptions<'_>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    watermark: i64,
) -> Result<(SelectionResult, HistoryReadWork)> {
    let mut work = HistoryReadWork::default();
    if let Some(source_id) = query.harness_id.as_deref() {
        if allowed_sources.is_some_and(|allowed| !allowed.iter().any(|id| id.as_str() == source_id))
        {
            return Ok((SelectionResult::empty(), work));
        }
        work.source_lookups += 1;
        let Some((source_key, bytes)) = lookup_source_record(connection, source_id)? else {
            return Ok((SelectionResult::empty(), work));
        };
        work.source_metadata_rows += 1;
        if bytes != source_id.as_bytes() {
            return Err(StoreError::Invalid("stored source ID is invalid"));
        }
        let stored_source = decode_stored_source(bytes)?;
        if stored_source != source_id {
            return Err(StoreError::Invalid("stored source ID is invalid"));
        }
        if options.host_history && !source_starts_with_host_prefix(&stored_source) {
            return Ok((SelectionResult::empty(), work));
        }
        let session_key = if let Some(session_id) = query.session_id.as_deref() {
            work.session_lookups += 1;
            match lookup_session_key(connection, source_key, session_id)? {
                Some(key) => Some(key),
                None => return Ok((SelectionResult::empty(), work)),
            }
        } else {
            None
        };
        let stream = SourceStream {
            source_key,
            source_id: stored_source,
            session_key,
        };
        let cursor = match query.before.as_ref() {
            Some(before) => CursorFilter::Before(before),
            None => CursorFilter::None,
        };
        let read_limit = query
            .limit
            .checked_add(1)
            .ok_or(StoreError::Invalid("observation page limit is invalid"))?;
        work.head_seeks += 1;
        let mut rows =
            query_stream_rows(connection, &stream, options, watermark, cursor, read_limit)?;
        work.selection_rows_fetched += rows.len();
        work.peak_open_streams = usize::from(!rows.is_empty());
        let has_more = rows.len() > query.limit;
        rows.truncate(query.limit);
        rows.reverse();
        return Ok((SelectionResult { rows, has_more }, work));
    }

    let mut context = MergeContext {
        connection,
        options,
        watermark,
        before: query.before.as_ref(),
        session_id: query.session_id.as_deref(),
        work: HistoryReadWork::default(),
        streams: Vec::new(),
        heap: BinaryHeap::new(),
    };
    if let Some(allowed) = allowed_sources {
        let mut records = Vec::with_capacity(allowed.len());
        for source in allowed {
            context.work.source_lookups += 1;
            let Some((source_key, bytes)) = lookup_source_record(connection, source.as_str())?
            else {
                continue;
            };
            context.work.source_metadata_rows += 1;
            if bytes != source.as_str().as_bytes() {
                return Err(StoreError::Invalid("stored source ID is invalid"));
            }
            let source_id = decode_stored_source(bytes)?;
            if source_id != source.as_str() {
                return Err(StoreError::Invalid("stored source ID is invalid"));
            }
            if options.host_history && !source_starts_with_host_prefix(&source_id) {
                continue;
            }
            records.push((source_key, source_id));
        }
        records.sort_by(|left, right| right.1.as_bytes().cmp(left.1.as_bytes()));
        for (source_key, source_id) in records {
            context.initialize_source(source_key, source_id)?;
        }
    } else {
        let mut boundary: Option<Vec<u8>> = None;
        loop {
            let rows =
                read_source_dictionary_page(connection, boundary.as_deref(), &mut context.work)?;
            if rows.is_empty() {
                break;
            }
            let count = rows.len();
            let last_boundary = rows.last().map(|(_, bytes)| bytes.clone());
            for (source_key, bytes) in rows {
                let source_id = decode_stored_source(bytes)?;
                if options.host_history && !source_starts_with_host_prefix(&source_id) {
                    continue;
                }
                context.initialize_source(source_key, source_id)?;
            }
            if count < v2_indexes::SOURCE_METADATA_PAGE_ROWS {
                break;
            }
            boundary = last_boundary;
        }
    }
    context.merge_page(query.limit)
}

struct MergeItem {
    key: SelectedKey,
    stream_index: usize,
}

impl Ord for MergeItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap pops the greatest item first. Larger timestamp, external
        // source bytes, event bytes and revision is the descending page order.
        self.key
            .observed_at_unix_ns
            .cmp(&other.key.observed_at_unix_ns)
            .then_with(|| {
                self.key
                    .source_id
                    .as_bytes()
                    .cmp(other.key.source_id.as_bytes())
            })
            .then_with(|| {
                self.key
                    .event_id
                    .as_bytes()
                    .cmp(other.key.event_id.as_bytes())
            })
            .then_with(|| self.key.revision.cmp(&other.key.revision))
            .then_with(|| self.stream_index.cmp(&other.stream_index))
    }
}

impl PartialOrd for MergeItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for MergeItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for MergeItem {}

struct MergeContext<'a> {
    connection: &'a Connection,
    options: CoreOptions<'a>,
    watermark: i64,
    before: Option<&'a ObservationPosition>,
    session_id: Option<&'a str>,
    work: HistoryReadWork,
    streams: Vec<SourceStream>,
    heap: BinaryHeap<MergeItem>,
}

impl<'a> MergeContext<'a> {
    fn initialize_source(&mut self, source_key: i64, source_id: String) -> Result<()> {
        let session_key = if let Some(session_id) = self.session_id {
            self.work.session_lookups += 1;
            match lookup_session_key(self.connection, source_key, session_id)? {
                Some(key) => Some(key),
                None => return Ok(()),
            }
        } else {
            None
        };
        let stream = SourceStream {
            source_key,
            source_id,
            session_key,
        };
        let cursor = match self.before {
            Some(before) => CursorFilter::Before(before),
            None => CursorFilter::None,
        };
        self.work.head_seeks += 1;
        let rows = query_stream_rows(
            self.connection,
            &stream,
            self.options,
            self.watermark,
            cursor,
            1,
        )?;
        self.work.selection_rows_fetched += rows.len();
        if let Some(row) = rows.into_iter().next() {
            let stream_index = self.streams.len();
            self.streams.push(stream);
            self.heap.push(MergeItem {
                key: row,
                stream_index,
            });
            self.work.peak_open_streams = self.work.peak_open_streams.max(self.heap.len());
        }
        Ok(())
    }

    fn advance_stream(&mut self, item: &MergeItem) -> Result<()> {
        let stream = self
            .streams
            .get(item.stream_index)
            .cloned()
            .ok_or(StoreError::Invalid(
                "compact history stream state is invalid",
            ))?;
        let observed_at = i64::try_from(item.key.observed_at_unix_ns)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        let cursor = CursorFilter::Tuple {
            observed_at,
            event_id: item.key.event_id.as_str(),
            revision: i64::from(item.key.revision),
        };
        self.work.next_seeks += 1;
        let rows = query_stream_rows(
            self.connection,
            &stream,
            self.options,
            self.watermark,
            cursor,
            1,
        )?;
        self.work.selection_rows_fetched += rows.len();
        if let Some(row) = rows.into_iter().next() {
            self.heap.push(MergeItem {
                key: row,
                stream_index: item.stream_index,
            });
            self.work.peak_open_streams = self.work.peak_open_streams.max(self.heap.len());
        }
        Ok(())
    }

    fn merge_page(mut self, limit: usize) -> Result<(SelectionResult, HistoryReadWork)> {
        let read_limit = limit
            .checked_add(1)
            .ok_or(StoreError::Invalid("observation page limit is invalid"))?;
        let mut newest_first = Vec::with_capacity(read_limit.min(self.heap.len()));
        while newest_first.len() < read_limit {
            let Some(item) = self.heap.pop() else {
                break;
            };
            if newest_first.len() + 1 < read_limit {
                self.advance_stream(&item)?;
            }
            newest_first.push(item.key);
        }
        let has_more = newest_first.len() > limit;
        newest_first.truncate(limit);
        newest_first.reverse();
        let work = self.work;
        Ok((
            SelectionResult {
                rows: newest_first,
                has_more,
            },
            work,
        ))
    }
}

fn decode_selected_session(
    session_key: Option<i64>,
    bytes: Option<Vec<u8>>,
) -> Result<Option<String>> {
    match (session_key, bytes) {
        (None, None) => Ok(None),
        (Some(_), Some(bytes)) => {
            let session_id = String::from_utf8(bytes)
                .map_err(|_| StoreError::Invalid("stored session ID is invalid"))?;
            v2_identity::validate_session_id(&session_id)
                .map_err(|_| StoreError::Invalid("stored session ID is invalid"))?;
            Ok(Some(session_id))
        }
        _ => Err(StoreError::Invalid("stored session identity is invalid")),
    }
}

fn hydrate_page(
    connection: &Connection,
    watermark: i64,
    rows: &[SelectedKey],
    work: &mut HistoryReadWork,
) -> Result<Vec<KernelObservation>> {
    let mut statement = connection.prepare(
        "SELECT o.source_key, s.source_id, o.scope, o.session_key, ss.session_id,
                o.worker_id, o.turn_id, o.operation_id, o.observed_at_unix_ns,
                length(CAST(o.kind_json AS BLOB)), o.kind_json, o.kind_code, o.state_code
         FROM agenturm_observations AS o
         JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE o.source_key = ?1 AND o.event_id = ?2 AND o.revision = ?3
           AND o.history_sequence <= ?4",
    )?;
    let mut observations = Vec::with_capacity(rows.len());
    for selected in rows {
        let mut result = statement.query(params![
            selected.source_key,
            selected.event_id,
            i64::from(selected.revision),
            watermark
        ])?;
        let Some(row) = result.next()? else {
            return Err(StoreError::Invalid("selected observation is missing"));
        };
        let source_key: i64 = row.get(0)?;
        if source_key != selected.source_key {
            return Err(StoreError::Invalid("stored observation source key changed"));
        }
        let source_bytes: Vec<u8> = row.get(1)?;
        let source_id = decode_stored_source(source_bytes)?;
        if source_id != selected.source_id {
            return Err(StoreError::Invalid(
                "stored observation source identity changed",
            ));
        }
        let scope_text: String = row.get(2)?;
        let session_key: Option<i64> = row.get(3)?;
        let session_bytes: Option<Vec<u8>> = row.get(4)?;
        let session_id = decode_selected_session(session_key, session_bytes)?;
        let worker_id: Option<String> = row.get(5)?;
        let turn_id: Option<String> = row.get(6)?;
        let operation_id: Option<String> = row.get(7)?;
        let observed_at: i64 = row.get(8)?;
        let observed_at_unix_ns = u64::try_from(observed_at)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        if observed_at_unix_ns != selected.observed_at_unix_ns {
            return Err(StoreError::Invalid("stored observation timestamp changed"));
        }
        // SQLite reports the stored field length separately; this rejects an
        // oversized payload before JSON decoding, although the selected
        // `kind_json` column may already be materialized for this row.
        let kind_length: i64 = row.get(9)?;
        if kind_length < 0 {
            return Err(StoreError::Invalid(
                "stored observation kind length is invalid",
            ));
        }
        let kind_length = usize::try_from(kind_length)
            .map_err(|_| StoreError::Invalid("stored observation kind length is invalid"))?;
        if kind_length > MAX_KIND_JSON_BYTES {
            return Err(StoreError::Invalid(
                "stored observation kind exceeds byte limit",
            ));
        }
        let kind_json: String = row.get(10)?;
        if kind_json.len() != kind_length {
            return Err(StoreError::Invalid(
                "stored observation kind length is invalid",
            ));
        }
        let kind_code: i64 = row.get(11)?;
        let state_code: Option<i64> = row.get(12)?;
        let kind = v2_kind::decode_kind_fields(kind_code, state_code, &kind_json)
            .map_err(|_| StoreError::Invalid("stored observation kind is invalid"))?;
        let scope = match scope_text.as_str() {
            "source" => {
                if session_id.is_some() {
                    return Err(StoreError::Invalid(
                        "stored observation scope does not match session identity",
                    ));
                }
                if worker_id.is_some() || turn_id.is_some() || operation_id.is_some() {
                    return Err(StoreError::Invalid("stored observation scope is invalid"));
                }
                KernelObservationScope::Source
            }
            "session" => {
                if session_id.is_none() {
                    return Err(StoreError::Invalid(
                        "stored observation scope does not match session identity",
                    ));
                }
                KernelObservationScope::Session
            }
            _ => return Err(StoreError::Invalid("unknown observation scope")),
        };
        let harness_id = ExtensionId::parse(source_id)
            .map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
        work.decoded_rows += 1;
        observations.push(KernelObservation {
            harness_id,
            event_id: selected.event_id.clone(),
            revision: selected.revision,
            identity: KernelObservationIdentity {
                scope,
                session_id,
                worker_id,
                turn_id,
                operation_id,
            },
            observed_at_unix_ns,
            kind,
        });
    }
    Ok(observations)
}

#[cfg(test)]
#[path = "v2_c07_tests.rs"]
mod c07_tests;
