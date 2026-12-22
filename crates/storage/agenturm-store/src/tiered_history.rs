//! Bounded, exact reader over compact hot observations and archived v4 records.
//!
//! The caller resolves the compact snapshot and owns the read transaction. It
//! passes that resolved watermark into [`query_in`], keeping locator selection,
//! hot hydration, archive hydration, and cursor construction inside the same
//! SQLite read fence. The source/time ordering deliberately uses a bounded SQL
//! result for v4. Format v5 uses one indexed stream per authorized
//! `(source_id, session_id)` owner and merges stream heads using source-ID
//! bytes, so it avoids global temporary ordering storage.
//!
//! Authorization is tier-specific: hot observations require an exact source
//! and session owner match; archived observations additionally require the
//! owner's access domain to match before their block can be read.

#![allow(dead_code)]

use crate::evidence_blocks::{
    EvidenceBlockError, EvidenceOwner, StoredEvidenceBlock, read_evidence_block_by_id_in,
    read_evidence_block_by_id_v5_in,
};
use crate::evidence_envelope::EvidenceEnvelopeV4;
use crate::evidence_locator::{self, EvidenceLocatorError, LocatorState, ObservationLocator};
use agenturm_kernel::{
    ExtensionId, MAX_DURABLE_SNAPSHOT_OBSERVATIONS, Observation, ObservationIdentity,
    ObservationKind, ObservationPage, ObservationPosition, ObservationScope, ReadSnapshot,
};
use agenturm_sqlite_metrics::StatementVmBudget;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display, Formatter};

const MAX_SOURCE_ID_BYTES: usize = 96;
const MAX_EVENT_ID_BYTES: usize = 256;
const MAX_SESSION_ID_BYTES: usize = 512;
const MAX_IDENTITY_ID_BYTES: usize = 512;
const MAX_KIND_JSON_BYTES: usize = 128 * 1024;
const DEFAULT_CANDIDATE_KEYS: usize = 4096;
/// Bound the caller-provided owner fan-out before any V5 stream is materialized.
const MAX_AUTHORIZED_OWNERS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResolvedCompactSnapshot {
    pub(crate) snapshot_id: ReadSnapshot,
    /// Admission sequence after applying the retention snapshot offset.
    pub(crate) history_watermark: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReadBudgets {
    /// Counts all records decompressed from blocks, including unrelated
    /// ordinals in a selected block.
    pub(crate) max_decoded_records: usize,
    /// Counts block uncompressed bytes before decompression is attempted.
    pub(crate) max_decoded_bytes: usize,
    /// Maximum calls to the exact D02 block reader.
    pub(crate) max_block_reads: usize,
    /// Maximum ordered locator candidates materialized for one page.
    pub(crate) max_candidate_keys: usize,
    /// Maximum ordered-stream locator read probes (including the terminal
    /// no-row read), latest-revision probes and their raw locator visits, plus
    /// candidate/archive locator revalidations. V5 callers must set this
    /// explicitly; there is no unapproved default.
    pub(crate) max_locator_work_units: Option<usize>,
    /// Maximum exact SQLite VM opcodes for one V5 read across completed
    /// statements. The reader stops after the first completed statement that
    /// crosses this ceiling; that statement may itself exceed it, and no
    /// further statement runs before returning incomplete coverage.
    pub(crate) max_vm_steps: Option<u64>,
    /// Maximum measured aggregate pager-cache hits plus misses for one V5
    /// read. Progress sampling is not a strict runtime ceiling and this is not
    /// physical disk I/O.
    pub(crate) max_pager_page_acquisitions: Option<u64>,
}

impl Default for ReadBudgets {
    fn default() -> Self {
        Self {
            max_decoded_records: 512,
            max_decoded_bytes: 1024 * 1024,
            max_block_reads: 8,
            max_candidate_keys: DEFAULT_CANDIDATE_KEYS,
            max_locator_work_units: None,
            max_vm_steps: None,
            max_pager_page_acquisitions: None,
        }
    }
}

pub(crate) struct TieredHistoryQuery<'a> {
    pub(crate) limit: usize,
    pub(crate) snapshot_id: Option<ReadSnapshot>,
    pub(crate) source_id: Option<&'a str>,
    pub(crate) session_id: Option<&'a str>,
    pub(crate) turn_id: Option<&'a str>,
    /// `Some(None)` explicitly selects records with no worker ID.
    pub(crate) worker_filter: Option<Option<&'a str>>,
    pub(crate) before: Option<&'a ObservationPosition>,
    /// Exact caller-authorized block owners. Source/session pairs form the
    /// access boundary for hot rows; the access domain is additionally checked
    /// against a cold block before its frame can be read.
    pub(crate) authorized_owners: &'a [EvidenceOwner],
    /// Suppress prior revisions for retained projections whose contract is
    /// "current revision only". Ordinary history leaves this false.
    pub(crate) latest_revision_only: bool,
    pub(crate) budgets: ReadBudgets,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Coverage {
    Complete,
    /// The bounded reader could not establish complete coverage. Continue at
    /// the same resolved snapshot, using this exclusive cursor (or the
    /// original `before` when it is `None`) and a larger budget.
    Incomplete {
        snapshot_id: ReadSnapshot,
        before: Option<ObservationPosition>,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ReadWork {
    pub(crate) candidate_keys: usize,
    /// Ordered locator stream reads and locator rows visited by latest-
    /// revision probes. A stream-exhaustion read is counted because it is an
    /// executed locator lookup, even when it returns no row.
    pub(crate) locator_visits: usize,
    pub(crate) latest_revision_probes: usize,
    pub(crate) revalidation_probes: usize,
    /// Sum of locator visits and the two probe classes above.
    pub(crate) locator_work_units: usize,
    /// Exact `SQLITE_STMTSTATUS_VM_STEP` totals for completed SQLite statements.
    pub(crate) sqlite_vm_steps: u64,
    /// Number of completed SQLite statements included in the exact VM total.
    pub(crate) completed_sql_statements: u64,
    /// Approximate SQLite progress callback count; not VM-step work.
    pub(crate) progress_callbacks: u64,
    /// Aggregate `SQLITE_DBSTATUS_CACHE_HIT + CACHE_MISS` deltas.
    pub(crate) pager_page_acquisitions: u64,
    pub(crate) pager_cache_misses: u64,
    /// Observed amount over the measured pager ceiling, if any. This does not
    /// bound the possible runtime overshoot within one VM opcode.
    pub(crate) pager_page_acquisition_overshoot: u64,
    pub(crate) decoded_records: usize,
    pub(crate) decoded_bytes: usize,
    pub(crate) block_reads: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TieredHistoryResult {
    pub(crate) page: ObservationPage,
    pub(crate) coverage: Coverage,
    pub(crate) work: ReadWork,
}

#[derive(Debug)]
pub(crate) enum TieredHistoryError {
    Invalid(&'static str),
    Corrupt(&'static str),
    StatementBudgetExceeded,
    Sqlite(rusqlite::Error),
    Evidence(String),
    Metrics(String),
    Serialization(serde_json::Error),
}

impl Display for TieredHistoryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(formatter, "invalid tiered history query: {message}"),
            Self::Corrupt(message) => write!(formatter, "corrupt tiered history: {message}"),
            Self::StatementBudgetExceeded => {
                formatter.write_str("tiered history read exceeded its statement VM budget")
            }
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::Evidence(message) => write!(formatter, "invalid archived evidence: {message}"),
            Self::Metrics(message) => write!(formatter, "SQLite pager metrics failed: {message}"),
            Self::Serialization(error) => Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for TieredHistoryError {}

impl From<rusqlite::Error> for TieredHistoryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for TieredHistoryError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

impl From<EvidenceBlockError> for TieredHistoryError {
    fn from(error: EvidenceBlockError) -> Self {
        match error {
            EvidenceBlockError::StatementBudgetExceeded => Self::StatementBudgetExceeded,
            EvidenceBlockError::Sqlite(error) => Self::Sqlite(error),
            error => Self::Evidence(error.to_string()),
        }
    }
}

impl From<EvidenceLocatorError> for TieredHistoryError {
    fn from(error: EvidenceLocatorError) -> Self {
        match error {
            EvidenceLocatorError::StatementBudgetExceeded => Self::StatementBudgetExceeded,
            EvidenceLocatorError::Sqlite(error) => Self::Sqlite(error),
            error => Self::Evidence(error.to_string()),
        }
    }
}

#[derive(Clone, Debug)]
struct Candidate {
    source_key: i64,
    source_id: String,
    session_id: Option<String>,
    event_id: String,
    revision: u32,
    history_sequence: Option<i64>,
    observed_at_unix_ns: u64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    state: CandidateState,
    block_id: Option<i64>,
    record_ordinal: Option<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CandidateState {
    Hot,
    Archive,
}

#[derive(Clone, Debug)]
struct DecodedArchive {
    owner: EvidenceOwner,
    block: StoredEvidenceBlock,
}

/// Reads one page from a caller-owned, already-resolved compact snapshot.
///
/// The function never opens a nested transaction and never resolves a second
/// watermark. Candidate selection and every subsequent read therefore use the
/// same transaction snapshot as the caller's compact history query.
pub(crate) fn query_in<F>(
    transaction: &Transaction<'_>,
    query: &TieredHistoryQuery<'_>,
    snapshot: ResolvedCompactSnapshot,
    project: F,
) -> Result<TieredHistoryResult, TieredHistoryError>
where
    F: Fn(&Observation) -> bool,
{
    if evidence_locator::validate_schema_v5(transaction).is_ok() {
        return Err(TieredHistoryError::Invalid(
            "format v5 requires the budgeted V5 tiered-history reader",
        ));
    }
    validate_query(query, snapshot)?;
    if query.authorized_owners.is_empty() {
        return Ok(empty_result(snapshot.snapshot_id));
    }

    let (mut candidates, candidate_overflow) =
        select_candidates(transaction, query, snapshot.history_watermark)?;
    candidates.sort_by(|left, right| compare_candidates(right, left));
    let mut work = ReadWork::default();
    let max_candidates = query.budgets.max_candidate_keys;
    if candidates.len() > max_candidates {
        candidates.truncate(max_candidates);
    }

    let mut observations = Vec::with_capacity(query.limit.saturating_add(1));
    let mut last_processed: Option<ObservationPosition> = None;
    let mut block_cache = BTreeMap::<i64, DecodedArchive>::new();
    let mut budget_incomplete = candidate_overflow;

    for candidate in candidates {
        if observations.len() > query.limit {
            break;
        }
        work.candidate_keys += 1;
        let locator =
            resolve_candidate_locator(transaction, &candidate, snapshot.history_watermark)?;
        let observation = match candidate.state {
            CandidateState::Hot => {
                if !hot_owner_is_authorized(&candidate, query) {
                    last_processed = Some(position_for(&candidate, snapshot.snapshot_id));
                    continue;
                }
                hydrate_hot(transaction, &candidate, &locator, None)?
            }
            CandidateState::Archive => {
                let block_id = candidate.block_id.ok_or(TieredHistoryError::Corrupt(
                    "archived candidate has no block ID",
                ))?;
                let ordinal = candidate.record_ordinal.ok_or(TieredHistoryError::Corrupt(
                    "archived candidate has no record ordinal",
                ))?;
                let Some(owner) = archive_owner_for_locator(transaction, &locator, query)? else {
                    // This owner/session pair is in scope, but the access
                    // domain does not authorize disclosure. Do not read its
                    // block or treat protected evidence as corruption.
                    last_processed = Some(position_for(&candidate, snapshot.snapshot_id));
                    continue;
                };
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    block_cache.entry(block_id)
                {
                    let (record_count, uncompressed_len) =
                        read_block_budget_metadata(transaction, block_id, None)?;
                    if record_count
                        > query
                            .budgets
                            .max_decoded_records
                            .saturating_sub(work.decoded_records)
                        || uncompressed_len
                            > query
                                .budgets
                                .max_decoded_bytes
                                .saturating_sub(work.decoded_bytes)
                        || work.block_reads >= query.budgets.max_block_reads
                    {
                        budget_incomplete = true;
                        break;
                    }
                    // This is the first point where frame bytes are loaded. The
                    // exact owner/scope and budget checks above precede it.
                    work.block_reads += 1;
                    let block = read_evidence_block_by_id_in(transaction, &owner, block_id)?;
                    if block.record_count != record_count
                        || block.uncompressed_len != uncompressed_len
                        || block.records.len() != record_count
                    {
                        return Err(TieredHistoryError::Corrupt(
                            "decoded block count or byte metadata changed",
                        ));
                    }
                    work.decoded_records =
                        work.decoded_records.checked_add(block.record_count).ok_or(
                            TieredHistoryError::Corrupt("decoded record work counter overflow"),
                        )?;
                    work.decoded_bytes = work
                        .decoded_bytes
                        .checked_add(block.uncompressed_len)
                        .ok_or(TieredHistoryError::Corrupt(
                            "decoded byte work counter overflow",
                        ))?;
                    entry.insert(DecodedArchive {
                        owner: owner.clone(),
                        block,
                    });
                }
                let decoded = block_cache
                    .get(&block_id)
                    .ok_or(TieredHistoryError::Corrupt(
                        "decoded archive block is missing from the bounded cache",
                    ))?;
                if owner != decoded.owner {
                    return Err(TieredHistoryError::Corrupt(
                        "one archive block was selected through conflicting access domains",
                    ));
                }
                hydrate_archive(&locator, decoded, ordinal)?
            }
        };
        last_processed = Some(position_for(&candidate, snapshot.snapshot_id));
        if project(&observation) {
            observations.push(observation);
        }
    }

    let extra_row = observations.len() > query.limit;
    observations.truncate(query.limit);
    observations.reverse();

    let has_more = extra_row || budget_incomplete;
    let coverage = if budget_incomplete && observations.is_empty() {
        Coverage::Incomplete {
            snapshot_id: snapshot.snapshot_id,
            before: last_processed.or_else(|| query.before.cloned()),
        }
    } else {
        Coverage::Complete
    };
    let has_more = has_more || matches!(coverage, Coverage::Incomplete { .. });
    Ok(TieredHistoryResult {
        page: ObservationPage {
            observations,
            has_more,
            snapshot_id: snapshot.snapshot_id,
        },
        coverage,
        work,
    })
}

/// V5-only ordered locator reader. V4 callers keep using [`query_in`] and its
/// exact V4 plan. The V5 path performs a lazy k-way merge over one ordered
/// `(source_key, session_id)` stream per authorized owner.
pub(crate) fn query_v5_in<F>(
    transaction: &Transaction<'_>,
    query: &TieredHistoryQuery<'_>,
    snapshot: ResolvedCompactSnapshot,
    project: F,
) -> Result<TieredHistoryResult, TieredHistoryError>
where
    F: Fn(&Observation) -> bool,
{
    validate_query(query, snapshot)?;
    let max_locator_work_units = query
        .budgets
        .max_locator_work_units
        .filter(|value| *value > 0)
        .ok_or(TieredHistoryError::Invalid(
            "V5 locator work budget is zero or absent",
        ))?;
    let max_vm_steps = query
        .budgets
        .max_vm_steps
        .filter(|value| *value > 0)
        .ok_or(TieredHistoryError::Invalid(
            "V5 VM-step budget is zero or absent",
        ))?;
    let max_pager_page_acquisitions = query
        .budgets
        .max_pager_page_acquisitions
        .filter(|value| *value > 0)
        .ok_or(TieredHistoryError::Invalid(
            "V5 pager-page-acquisition budget is zero or absent",
        ))?;
    if query.authorized_owners.is_empty() {
        return Ok(empty_result(snapshot.snapshot_id));
    }

    let connection: &Connection = transaction;
    let pager_scope = agenturm_sqlite_metrics::PagerPageScope::start(connection)
        .map_err(|error| TieredHistoryError::Metrics(error.to_string()))?;
    let vm_scope = agenturm_sqlite_metrics::StatementVmScope::start(connection)
        .map_err(|error| TieredHistoryError::Metrics(error.to_string()))?;
    let budget = StatementVmBudget::new(&vm_scope, max_vm_steps);
    let progress_guard = agenturm_sqlite_metrics::PagerProgressGuard::install(
        connection,
        max_pager_page_acquisitions,
    )
    .map_err(|error| TieredHistoryError::Metrics(error.to_string()))?;

    let mut state = V5ReadState::default();
    let run_result = run_v5_read(
        transaction,
        query,
        snapshot,
        max_locator_work_units,
        max_pager_page_acquisitions,
        &pager_scope,
        budget,
        &mut state,
        project,
    );
    let progress = progress_guard
        .snapshot()
        .map_err(|error| TieredHistoryError::Metrics(error.to_string()))?;
    let vm = vm_scope
        .snapshot()
        .map_err(|error| TieredHistoryError::Metrics(error.to_string()))?;
    drop(progress_guard);
    state.work.sqlite_vm_steps = vm.vm_steps;
    state.work.completed_sql_statements = vm.completed_statements;
    state.work.progress_callbacks = progress.progress_callbacks;

    match run_result {
        Ok(()) => {}
        Err(TieredHistoryError::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
            if error.code == rusqlite::ErrorCode::OperationInterrupted
                && progress.stopped.is_some() =>
        {
            state.budget_incomplete = true;
        }
        Err(error) => return Err(error),
    }
    state.budget_incomplete |= progress.stopped.is_some();

    let pager = pager_scope
        .snapshot()
        .map_err(|error| TieredHistoryError::Metrics(error.to_string()))?;
    state.work.pager_page_acquisitions = pager.page_acquisitions();
    state.work.pager_cache_misses = pager.cache_misses;
    state.work.pager_page_acquisition_overshoot = state
        .work
        .pager_page_acquisitions
        .saturating_sub(max_pager_page_acquisitions);
    if state.work.pager_page_acquisitions > max_pager_page_acquisitions
        || state.work.sqlite_vm_steps > max_vm_steps
    {
        state.budget_incomplete = true;
    }

    let extra_row = state.observations.len() > query.limit;
    state.observations.truncate(query.limit);
    state.observations.reverse();
    let coverage = if state.budget_incomplete {
        let before = state
            .observations
            .first()
            .map(|observation| position_for_observation(observation, snapshot.snapshot_id))
            .or(state.last_processed)
            .or_else(|| query.before.cloned());
        Coverage::Incomplete {
            snapshot_id: snapshot.snapshot_id,
            before,
        }
    } else {
        Coverage::Complete
    };
    Ok(TieredHistoryResult {
        page: ObservationPage {
            observations: state.observations,
            has_more: extra_row || state.budget_incomplete,
            snapshot_id: snapshot.snapshot_id,
        },
        coverage,
        work: state.work,
    })
}

#[derive(Default)]
struct V5ReadState {
    observations: Vec<Observation>,
    last_processed: Option<ObservationPosition>,
    work: ReadWork,
    budget_incomplete: bool,
}

#[allow(clippy::too_many_arguments)]
fn run_v5_read<F>(
    transaction: &Transaction<'_>,
    query: &TieredHistoryQuery<'_>,
    snapshot: ResolvedCompactSnapshot,
    max_locator_work_units: usize,
    max_pager_page_acquisitions: u64,
    pager_scope: &agenturm_sqlite_metrics::PagerPageScope<'_>,
    budget: StatementVmBudget<'_, '_>,
    state: &mut V5ReadState,
    project: F,
) -> Result<(), TieredHistoryError>
where
    F: Fn(&Observation) -> bool,
{
    let mut merge = CandidateMerge::new(
        transaction,
        query,
        snapshot,
        max_locator_work_units,
        max_pager_page_acquisitions,
        pager_scope,
        budget,
        &mut state.work,
    )?;
    if merge.stopped_budget {
        state.budget_incomplete = true;
        return Ok(());
    }
    let mut latest_revisions = BTreeMap::<(i64, String), u32>::new();
    let mut block_cache = BTreeMap::<i64, DecodedArchive>::new();

    loop {
        if state.observations.len() > query.limit {
            break;
        }
        if state.work.candidate_keys >= query.budgets.max_candidate_keys {
            let extra = merge.next(&mut latest_revisions, &mut state.work, budget)?;
            state.budget_incomplete = extra.is_some() || merge.stopped_budget;
            break;
        }
        let Some(candidate) = merge.next(&mut latest_revisions, &mut state.work, budget)? else {
            state.budget_incomplete |= merge.stopped_budget;
            break;
        };
        state.work.candidate_keys += 1;
        if !charge_probe(
            &mut state.work,
            max_locator_work_units,
            ProbeKind::Revalidation,
        ) {
            state.budget_incomplete = true;
            break;
        }
        let outcome = match resolve_v5_candidate(
            transaction,
            query,
            snapshot,
            &candidate,
            max_locator_work_units,
            max_pager_page_acquisitions,
            pager_scope,
            budget,
            &mut state.work,
            &mut block_cache,
        ) {
            Ok(outcome) => outcome,
            Err(TieredHistoryError::StatementBudgetExceeded) => {
                state.budget_incomplete = true;
                break;
            }
            Err(error) => return Err(error),
        };
        match outcome {
            V5CandidateOutcome::Observation(observation) => {
                state.last_processed = Some(position_for(&candidate, snapshot.snapshot_id));
                if project(&observation) {
                    state.observations.push(*observation);
                }
            }
            V5CandidateOutcome::Filtered => {
                state.last_processed = Some(position_for(&candidate, snapshot.snapshot_id));
            }
            V5CandidateOutcome::BudgetIncomplete => {
                state.budget_incomplete = true;
                break;
            }
        }
        if pager_limit_reached(pager_scope, max_pager_page_acquisitions, &mut state.work)? {
            state.budget_incomplete = true;
            break;
        }
    }
    Ok(())
}

enum V5CandidateOutcome {
    Observation(Box<Observation>),
    Filtered,
    BudgetIncomplete,
}

#[allow(clippy::too_many_arguments)]
fn resolve_v5_candidate(
    transaction: &Transaction<'_>,
    query: &TieredHistoryQuery<'_>,
    snapshot: ResolvedCompactSnapshot,
    candidate: &Candidate,
    max_locator_work_units: usize,
    max_pager_page_acquisitions: u64,
    pager_scope: &agenturm_sqlite_metrics::PagerPageScope<'_>,
    budget: StatementVmBudget<'_, '_>,
    work: &mut ReadWork,
    block_cache: &mut BTreeMap<i64, DecodedArchive>,
) -> Result<V5CandidateOutcome, TieredHistoryError> {
    let locator =
        resolve_candidate_locator_v5(transaction, candidate, snapshot.history_watermark, budget)?;
    if pager_limit_reached(pager_scope, max_pager_page_acquisitions, work)? {
        return Ok(V5CandidateOutcome::BudgetIncomplete);
    }
    let observation = match candidate.state {
        CandidateState::Hot => {
            if !hot_owner_is_authorized(candidate, query) {
                return Ok(V5CandidateOutcome::Filtered);
            }
            hydrate_hot(transaction, candidate, &locator, Some(budget))?
        }
        CandidateState::Archive => {
            let block_id = candidate.block_id.ok_or(TieredHistoryError::Corrupt(
                "archived candidate has no block ID",
            ))?;
            let ordinal = candidate.record_ordinal.ok_or(TieredHistoryError::Corrupt(
                "archived candidate has no record ordinal",
            ))?;
            let owner = match archive_owner_for_locator_v5(
                transaction,
                &locator,
                query,
                work,
                max_locator_work_units,
                max_pager_page_acquisitions,
                pager_scope,
                budget,
            )? {
                ArchiveOwnerLookup::Authorized(owner) => owner,
                ArchiveOwnerLookup::Denied => return Ok(V5CandidateOutcome::Filtered),
                ArchiveOwnerLookup::Budget => return Ok(V5CandidateOutcome::BudgetIncomplete),
            };
            if let std::collections::btree_map::Entry::Vacant(entry) = block_cache.entry(block_id) {
                let (record_count, uncompressed_len) =
                    read_block_budget_metadata(transaction, block_id, Some(budget))?;
                if record_count
                    > query
                        .budgets
                        .max_decoded_records
                        .saturating_sub(work.decoded_records)
                    || uncompressed_len
                        > query
                            .budgets
                            .max_decoded_bytes
                            .saturating_sub(work.decoded_bytes)
                    || work.block_reads >= query.budgets.max_block_reads
                {
                    return Ok(V5CandidateOutcome::BudgetIncomplete);
                }
                work.block_reads += 1;
                let block =
                    match read_evidence_block_by_id_v5_in(transaction, &owner, block_id, budget) {
                        Ok(block) => block,
                        Err(EvidenceBlockError::StatementBudgetExceeded) => {
                            return Ok(V5CandidateOutcome::BudgetIncomplete);
                        }
                        Err(error) => return Err(error.into()),
                    };
                if block.record_count != record_count
                    || block.uncompressed_len != uncompressed_len
                    || block.records.len() != record_count
                {
                    return Err(TieredHistoryError::Corrupt(
                        "decoded block count or byte metadata changed",
                    ));
                }
                work.decoded_records = work.decoded_records.checked_add(block.record_count).ok_or(
                    TieredHistoryError::Corrupt("decoded record work counter overflow"),
                )?;
                work.decoded_bytes = work
                    .decoded_bytes
                    .checked_add(block.uncompressed_len)
                    .ok_or(TieredHistoryError::Corrupt(
                        "decoded byte work counter overflow",
                    ))?;
                entry.insert(DecodedArchive {
                    owner: owner.clone(),
                    block,
                });
            }
            let decoded = block_cache
                .get(&block_id)
                .ok_or(TieredHistoryError::Corrupt(
                    "decoded archive block is missing from the bounded cache",
                ))?;
            if owner != decoded.owner {
                return Err(TieredHistoryError::Corrupt(
                    "one archive block was selected through conflicting access domains",
                ));
            }
            hydrate_archive(&locator, decoded, ordinal)?
        }
    };
    Ok(V5CandidateOutcome::Observation(Box::new(observation)))
}

#[derive(Clone)]
struct StreamKey {
    observed_at_unix_ns: i64,
    event_id: String,
    revision: i64,
}

#[derive(Clone)]
enum InitialStreamBound {
    None,
    BeforeTime(i64),
    ThroughTime(i64),
    BeforeKey(StreamKey),
}

struct OwnerStream {
    source_key: i64,
    source_id: String,
    session_id: Option<String>,
    initial_bound: InitialStreamBound,
    keyset: Option<StreamKey>,
    exhausted: bool,
}

struct CandidateMerge<'a> {
    streams: Vec<OwnerStream>,
    heads: Vec<Option<Candidate>>,
    transaction: &'a Transaction<'a>,
    query: &'a TieredHistoryQuery<'a>,
    watermark: i64,
    max_locator_work_units: usize,
    max_pager_page_acquisitions: u64,
    pager_scope: &'a agenturm_sqlite_metrics::PagerPageScope<'a>,
    stopped_budget: bool,
}

impl<'a> CandidateMerge<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        transaction: &'a Transaction<'a>,
        query: &'a TieredHistoryQuery<'a>,
        snapshot: ResolvedCompactSnapshot,
        max_locator_work_units: usize,
        max_pager_page_acquisitions: u64,
        pager_scope: &'a agenturm_sqlite_metrics::PagerPageScope<'a>,
        budget: StatementVmBudget<'_, '_>,
        work: &mut ReadWork,
    ) -> Result<Self, TieredHistoryError> {
        let mut streams = Vec::new();
        let mut unique_owners = BTreeSet::<(String, Option<String>)>::new();
        for owner in query.authorized_owners {
            if query
                .source_id
                .is_some_and(|source_id| source_id != owner.source_id())
                || query
                    .session_id
                    .is_some_and(|session_id| owner.session_id() != Some(session_id))
            {
                continue;
            }
            let key = (
                owner.source_id().to_owned(),
                owner.session_id().map(str::to_owned),
            );
            if !unique_owners.insert(key.clone()) {
                continue;
            }
            if pager_limit_reached(pager_scope, max_pager_page_acquisitions, work)? {
                return Ok(Self {
                    heads: (0..streams.len()).map(|_| None).collect(),
                    streams,
                    transaction,
                    query,
                    watermark: snapshot.history_watermark,
                    max_locator_work_units,
                    max_pager_page_acquisitions,
                    pager_scope,
                    stopped_budget: true,
                });
            }
            let source_key: Option<i64> = transaction
                .query_row(
                    "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id=?1",
                    [key.0.as_bytes()],
                    |row| row.get(0),
                )
                .optional()?;
            if budget.exceeded() {
                return Ok(Self {
                    heads: (0..streams.len()).map(|_| None).collect(),
                    streams,
                    transaction,
                    query,
                    watermark: snapshot.history_watermark,
                    max_locator_work_units,
                    max_pager_page_acquisitions,
                    pager_scope,
                    stopped_budget: true,
                });
            }
            if pager_limit_reached(pager_scope, max_pager_page_acquisitions, work)? {
                return Ok(Self {
                    heads: (0..streams.len()).map(|_| None).collect(),
                    streams,
                    transaction,
                    query,
                    watermark: snapshot.history_watermark,
                    max_locator_work_units,
                    max_pager_page_acquisitions,
                    pager_scope,
                    stopped_budget: true,
                });
            }
            let Some(source_key) = source_key else {
                continue;
            };
            if source_key <= 0 {
                return Err(TieredHistoryError::Corrupt(
                    "stored owner source key is invalid",
                ));
            }
            let initial_bound = match query.before {
                None => InitialStreamBound::None,
                Some(before) => {
                    let ordering = key.0.as_bytes().cmp(before.harness_id.as_bytes());
                    let time = i64::try_from(before.observed_at_unix_ns)
                        .map_err(|_| TieredHistoryError::Invalid("cursor timestamp"))?;
                    match ordering {
                        Ordering::Less => InitialStreamBound::ThroughTime(time),
                        Ordering::Equal => InitialStreamBound::BeforeKey(StreamKey {
                            observed_at_unix_ns: time,
                            event_id: before.event_id.clone(),
                            revision: i64::from(before.revision),
                        }),
                        Ordering::Greater => InitialStreamBound::BeforeTime(time),
                    }
                }
            };
            streams.push(OwnerStream {
                source_key,
                source_id: key.0,
                session_id: key.1,
                initial_bound,
                keyset: None,
                exhausted: false,
            });
        }
        Ok(Self {
            heads: (0..streams.len()).map(|_| None).collect(),
            streams,
            transaction,
            query,
            watermark: snapshot.history_watermark,
            max_locator_work_units,
            max_pager_page_acquisitions,
            pager_scope,
            stopped_budget: false,
        })
    }

    fn next(
        &mut self,
        latest_revisions: &mut BTreeMap<(i64, String), u32>,
        work: &mut ReadWork,
        budget: StatementVmBudget<'_, '_>,
    ) -> Result<Option<Candidate>, TieredHistoryError> {
        if self.stopped_budget {
            return Ok(None);
        }
        for index in 0..self.streams.len() {
            if self.heads[index].is_none() && !self.streams[index].exhausted {
                let next = next_owner_candidate(
                    self.transaction,
                    self.query,
                    self.watermark,
                    &mut self.streams[index],
                    latest_revisions,
                    work,
                    self.max_locator_work_units,
                    self.max_pager_page_acquisitions,
                    self.pager_scope,
                    budget,
                )?;
                match next {
                    Some(candidate) => self.heads[index] = Some(candidate),
                    None if !self.streams[index].exhausted => {
                        let _ = pager_limit_reached(
                            self.pager_scope,
                            self.max_pager_page_acquisitions,
                            work,
                        )?;
                        self.stopped_budget = true;
                        return Ok(None);
                    }
                    None => self.streams[index].exhausted = true,
                }
            }
        }
        let best = self
            .heads
            .iter()
            .enumerate()
            .filter_map(|(index, candidate)| candidate.as_ref().map(|row| (index, row)))
            .max_by(|(_, left), (_, right)| compare_candidates(left, right))
            .map(|(index, _)| index);
        Ok(best.and_then(|index| self.heads[index].take()))
    }
}

#[allow(clippy::too_many_arguments)]
fn next_owner_candidate(
    transaction: &Transaction<'_>,
    query: &TieredHistoryQuery<'_>,
    watermark: i64,
    stream: &mut OwnerStream,
    latest_revisions: &mut BTreeMap<(i64, String), u32>,
    work: &mut ReadWork,
    max_locator_work_units: usize,
    max_pager_page_acquisitions: u64,
    pager_scope: &agenturm_sqlite_metrics::PagerPageScope<'_>,
    budget: StatementVmBudget<'_, '_>,
) -> Result<Option<Candidate>, TieredHistoryError> {
    loop {
        if work.locator_work_units >= max_locator_work_units
            || pager_limit_reached(pager_scope, max_pager_page_acquisitions, work)?
        {
            return Ok(None);
        }
        if !charge_probe(work, max_locator_work_units, ProbeKind::LocatorVisit) {
            return Ok(None);
        }
        let mut sql = String::from(
            "SELECT locator.source_key, source.source_id, locator.session_id,
                    locator.event_id, locator.revision, locator.history_sequence,
                    locator.observed_at_unix_ns, locator.worker_id, locator.turn_id,
                    locator.state, locator.block_id, locator.record_ordinal
             FROM agenturm_v4_observation_locators AS locator
             JOIN agenturm_v2_source_keys AS source
               ON source.source_key=locator.source_key
             WHERE locator.source_key=?1
               AND locator.session_id IS ?2
               AND locator.state IN ('hot', 'archive')",
        );
        let mut bindings = vec![
            Value::Integer(stream.source_key),
            stream
                .session_id
                .as_ref()
                .map_or(Value::Null, |value| Value::Text(value.clone())),
        ];
        let bound = if let Some(keyset) = &stream.keyset {
            Some(InitialStreamBound::BeforeKey(keyset.clone()))
        } else {
            match &stream.initial_bound {
                InitialStreamBound::None => None,
                bound => Some(bound.clone()),
            }
        };
        match bound {
            None => {}
            Some(InitialStreamBound::BeforeTime(time)) => {
                sql.push_str(" AND locator.observed_at_unix_ns < ?3");
                bindings.push(Value::Integer(time));
            }
            Some(InitialStreamBound::ThroughTime(time)) => {
                sql.push_str(" AND locator.observed_at_unix_ns <= ?3");
                bindings.push(Value::Integer(time));
            }
            Some(InitialStreamBound::BeforeKey(key)) => {
                sql.push_str(
                    " AND (locator.observed_at_unix_ns, locator.event_id COLLATE BINARY,
                           locator.revision) < (?3, ?4 COLLATE BINARY, ?5)",
                );
                bindings.extend([
                    Value::Integer(key.observed_at_unix_ns),
                    Value::Text(key.event_id),
                    Value::Integer(key.revision),
                ]);
            }
            Some(InitialStreamBound::None) => unreachable!("None bound is omitted above"),
        }
        sql.push_str(
            " ORDER BY locator.observed_at_unix_ns DESC,
                      locator.event_id COLLATE BINARY DESC,
                      locator.revision DESC
              LIMIT 1",
        );
        let raw: Option<Candidate> = transaction
            .query_row(&sql, params_from_iter(bindings.iter().cloned()), |row| {
                let source_bytes: Vec<u8> = row.get(1)?;
                let source_id = String::from_utf8(source_bytes).map_err(|_| {
                    rusqlite::Error::FromSqlConversionFailure(
                        1,
                        rusqlite::types::Type::Blob,
                        Box::new(std::io::Error::other("stored source ID is not UTF-8")),
                    )
                })?;
                let revision_value: i64 = row.get(4)?;
                let revision = u32::try_from(revision_value)
                    .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(4, revision_value))?;
                let observed_value: i64 = row.get(6)?;
                let observed_at_unix_ns = u64::try_from(observed_value)
                    .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(6, observed_value))?;
                let record_ordinal_value: Option<i64> = row.get(11)?;
                let record_ordinal = record_ordinal_value
                    .map(|value| {
                        u8::try_from(value)
                            .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(11, value))
                    })
                    .transpose()?;
                let state = match row.get::<_, String>(9)?.as_str() {
                    "hot" => CandidateState::Hot,
                    "archive" => CandidateState::Archive,
                    _ => {
                        return Err(rusqlite::Error::InvalidColumnType(
                            9,
                            "state".to_owned(),
                            rusqlite::types::Type::Text,
                        ));
                    }
                };
                Ok(Candidate {
                    source_key: row.get(0)?,
                    source_id,
                    session_id: row.get(2)?,
                    event_id: row.get(3)?,
                    revision,
                    history_sequence: Some(row.get(5)?),
                    observed_at_unix_ns,
                    worker_id: row.get(7)?,
                    turn_id: row.get(8)?,
                    state,
                    block_id: row.get(10)?,
                    record_ordinal,
                })
            })
            .optional()?;
        if budget.exceeded() {
            return Ok(None);
        }
        let Some(candidate) = raw else {
            stream.exhausted = true;
            return Ok(None);
        };
        stream.keyset = Some(StreamKey {
            observed_at_unix_ns: i64::try_from(candidate.observed_at_unix_ns)
                .map_err(|_| TieredHistoryError::Corrupt("stored timestamp is out of range"))?,
            event_id: candidate.event_id.clone(),
            revision: i64::from(candidate.revision),
        });
        if pager_limit_reached(pager_scope, max_pager_page_acquisitions, work)? {
            return Ok(None);
        }
        validate_source(&candidate.source_id)
            .map_err(|_| TieredHistoryError::Corrupt("stored source ID is invalid"))?;
        validate_id(&candidate.event_id, MAX_EVENT_ID_BYTES, "stored event ID")
            .map_err(|_| TieredHistoryError::Corrupt("stored event ID is invalid"))?;
        let history_sequence = candidate
            .history_sequence
            .ok_or(TieredHistoryError::Corrupt(
                "V5 stream candidate has no history sequence",
            ))?;
        if history_sequence <= 0 {
            return Err(TieredHistoryError::Corrupt(
                "stored locator history sequence is invalid",
            ));
        }
        if history_sequence > watermark
            || query
                .turn_id
                .is_some_and(|turn| candidate.turn_id.as_deref() != Some(turn))
            || query
                .worker_filter
                .is_some_and(|worker| candidate.worker_id.as_deref() != worker)
        {
            continue;
        }
        if candidate.state == CandidateState::Archive
            && (candidate.block_id.is_none() || candidate.record_ordinal.is_none())
        {
            return Err(TieredHistoryError::Corrupt(
                "archived locator target is incomplete",
            ));
        }
        if query.latest_revision_only {
            let key = (candidate.source_key, candidate.event_id.clone());
            let latest = if let Some(revision) = latest_revisions.get(&key) {
                *revision
            } else {
                if !charge_probe(work, max_locator_work_units, ProbeKind::LatestRevision) {
                    return Ok(None);
                }
                let latest = latest_revision_at_watermark(
                    transaction,
                    candidate.source_key,
                    &candidate.event_id,
                    watermark,
                    work,
                    max_locator_work_units,
                    max_pager_page_acquisitions,
                    pager_scope,
                    budget,
                )?;
                let Some(latest) = latest else {
                    return Ok(None);
                };
                latest_revisions.insert(key, latest);
                latest
            };
            if candidate.revision != latest {
                continue;
            }
        }
        return Ok(Some(candidate));
    }
}

#[allow(clippy::too_many_arguments)]
fn latest_revision_at_watermark(
    transaction: &Transaction<'_>,
    source_key: i64,
    event_id: &str,
    watermark: i64,
    work: &mut ReadWork,
    max_locator_work_units: usize,
    max_pager_page_acquisitions: u64,
    pager_scope: &agenturm_sqlite_metrics::PagerPageScope<'_>,
    budget: StatementVmBudget<'_, '_>,
) -> Result<Option<u32>, TieredHistoryError> {
    let found = {
        let mut statement = transaction.prepare(
            "SELECT revision, history_sequence
             FROM agenturm_v4_observation_locators
             WHERE source_key=?1 AND event_id=?2 COLLATE BINARY
             ORDER BY revision DESC",
        )?;
        let mut rows = statement.query(params![source_key, event_id])?;
        let mut found = None;
        loop {
            if work.locator_work_units >= max_locator_work_units
                || pager_limit_reached(pager_scope, max_pager_page_acquisitions, work)?
            {
                return Ok(None);
            }
            if !charge_probe(work, max_locator_work_units, ProbeKind::LocatorVisit) {
                return Ok(None);
            }
            let Some(row) = rows.next()? else {
                break;
            };
            let revision = row.get::<_, i64>(0)?;
            let sequence = row.get::<_, i64>(1)?;
            if sequence <= 0 {
                return Err(TieredHistoryError::Corrupt(
                    "latest-revision probe found an invalid sequence",
                ));
            }
            if pager_limit_reached(pager_scope, max_pager_page_acquisitions, work)? {
                return Ok(None);
            }
            if sequence <= watermark {
                found = Some(u32::try_from(revision).map_err(|_| {
                    TieredHistoryError::Corrupt("latest locator revision is invalid")
                })?);
                break;
            }
        }
        found
    };
    if budget.exceeded() {
        return Ok(None);
    }
    Ok(found)
}

#[derive(Clone, Copy)]
enum ProbeKind {
    LocatorVisit,
    LatestRevision,
    Revalidation,
}

fn charge_probe(work: &mut ReadWork, maximum: usize, kind: ProbeKind) -> bool {
    if work.locator_work_units >= maximum {
        return false;
    }
    work.locator_work_units += 1;
    match kind {
        ProbeKind::LocatorVisit => work.locator_visits += 1,
        ProbeKind::LatestRevision => work.latest_revision_probes += 1,
        ProbeKind::Revalidation => work.revalidation_probes += 1,
    }
    true
}

fn pager_limit_reached(
    pager_scope: &agenturm_sqlite_metrics::PagerPageScope<'_>,
    maximum: u64,
    work: &mut ReadWork,
) -> Result<bool, TieredHistoryError> {
    let counters = pager_scope
        .snapshot()
        .map_err(|error| TieredHistoryError::Metrics(error.to_string()))?;
    work.pager_page_acquisitions = counters.page_acquisitions();
    work.pager_cache_misses = counters.cache_misses;
    Ok(work.pager_page_acquisitions >= maximum)
}

fn empty_result(snapshot_id: ReadSnapshot) -> TieredHistoryResult {
    TieredHistoryResult {
        page: ObservationPage {
            observations: Vec::new(),
            has_more: false,
            snapshot_id,
        },
        coverage: Coverage::Complete,
        work: ReadWork::default(),
    }
}

fn position_for_observation(
    observation: &Observation,
    snapshot_id: ReadSnapshot,
) -> ObservationPosition {
    ObservationPosition {
        observed_at_unix_ns: observation.observed_at_unix_ns,
        harness_id: observation.harness_id.as_str().to_owned(),
        event_id: observation.event_id.clone(),
        revision: observation.revision,
        snapshot_id,
    }
}

fn validate_query(
    query: &TieredHistoryQuery<'_>,
    snapshot: ResolvedCompactSnapshot,
) -> Result<(), TieredHistoryError> {
    if query.limit == 0 || query.limit > MAX_DURABLE_SNAPSHOT_OBSERVATIONS {
        return Err(TieredHistoryError::Invalid("page limit"));
    }
    if snapshot.history_watermark < 0 {
        return Err(TieredHistoryError::Corrupt("negative snapshot watermark"));
    }
    if query
        .snapshot_id
        .is_some_and(|requested| requested != snapshot.snapshot_id)
    {
        return Err(TieredHistoryError::Invalid(
            "resolved snapshot differs from query snapshot",
        ));
    }
    if query.budgets.max_candidate_keys == 0 {
        return Err(TieredHistoryError::Invalid("candidate key budget is zero"));
    }
    if query.authorized_owners.len() > MAX_AUTHORIZED_OWNERS {
        return Err(TieredHistoryError::Invalid(
            "authorized owner count exceeds its bound",
        ));
    }
    if let Some(source_id) = query.source_id {
        validate_source(source_id)?;
    }
    if let Some(session_id) = query.session_id {
        validate_id(session_id, MAX_SESSION_ID_BYTES, "session ID")?;
    }
    if let Some(turn_id) = query.turn_id {
        validate_id(turn_id, MAX_IDENTITY_ID_BYTES, "turn ID")?;
    }
    if let Some(Some(worker_id)) = query.worker_filter {
        validate_id(worker_id, MAX_IDENTITY_ID_BYTES, "worker ID")?;
    }
    if let Some(before) = query.before {
        validate_source(&before.harness_id)?;
        validate_id(&before.event_id, MAX_EVENT_ID_BYTES, "event ID")?;
        if before.observed_at_unix_ns > i64::MAX as u64
            || before.snapshot_id != snapshot.snapshot_id
            || query
                .source_id
                .is_some_and(|source_id| source_id != before.harness_id)
        {
            return Err(TieredHistoryError::Invalid(
                "cursor does not match the query scope or snapshot",
            ));
        }
        if !query
            .authorized_owners
            .iter()
            .any(|owner| owner.source_id() == before.harness_id)
        {
            return Err(TieredHistoryError::Invalid(
                "cursor source is outside the authorized owner scope",
            ));
        }
    }
    for owner in query.authorized_owners {
        validate_source(owner.source_id())?;
        if let Some(session_id) = owner.session_id() {
            validate_id(session_id, MAX_SESSION_ID_BYTES, "owner session ID")?;
        }
    }
    Ok(())
}

fn validate_source(source_id: &str) -> Result<(), TieredHistoryError> {
    validate_id(source_id, MAX_SOURCE_ID_BYTES, "source ID")?;
    ExtensionId::parse(source_id.to_owned())
        .map(|_| ())
        .map_err(|_| TieredHistoryError::Invalid("source ID"))
}

fn validate_id(
    value: &str,
    max_bytes: usize,
    label: &'static str,
) -> Result<(), TieredHistoryError> {
    if value.is_empty()
        || value.len() > max_bytes
        || value.contains('\0')
        || !value.as_bytes()[0].is_ascii_alphanumeric()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
    {
        return Err(TieredHistoryError::Invalid(label));
    }
    Ok(())
}

fn select_candidates(
    transaction: &Transaction<'_>,
    query: &TieredHistoryQuery<'_>,
    watermark: i64,
) -> Result<(Vec<Candidate>, bool), TieredHistoryError> {
    let mut bindings = Vec::<Value>::new();
    let mut owner_values = Vec::with_capacity(query.authorized_owners.len());
    for owner in query.authorized_owners {
        owner_values.push("(?, ?)".to_owned());
        bindings.push(Value::Blob(owner.source_id().as_bytes().to_vec()));
        bindings.push(
            owner
                .session_id()
                .map_or(Value::Null, |value| Value::Text(value.to_owned())),
        );
    }
    let mut clauses = vec![
        "locator.state IN ('hot', 'archive')".to_owned(),
        "locator.history_sequence <= ?".to_owned(),
    ];
    bindings.push(Value::Integer(watermark));
    if let Some(source_id) = query.source_id {
        clauses.push("source.source_id = ?".into());
        bindings.push(Value::Blob(source_id.as_bytes().to_vec()));
    }
    if let Some(session_id) = query.session_id {
        clauses.push("locator.session_id = ?".into());
        bindings.push(Value::Text(session_id.to_owned()));
    }
    if let Some(turn_id) = query.turn_id {
        clauses.push("locator.turn_id = ?".into());
        bindings.push(Value::Text(turn_id.to_owned()));
    }
    match query.worker_filter {
        Some(Some(worker_id)) => {
            clauses.push("locator.worker_id = ?".into());
            bindings.push(Value::Text(worker_id.to_owned()));
        }
        Some(None) => clauses.push("locator.worker_id IS NULL".into()),
        None => {}
    }
    if query.latest_revision_only {
        clauses.push(
            "NOT EXISTS (
                 SELECT 1 FROM agenturm_v4_observation_locators AS newer
                 WHERE newer.source_key=locator.source_key
                   AND newer.event_id=locator.event_id COLLATE BINARY
                   AND newer.revision>locator.revision
                   AND newer.history_sequence<=?
             )"
            .into(),
        );
        bindings.push(Value::Integer(watermark));
    }
    if let Some(before) = query.before {
        clauses.push(
            "(locator.observed_at_unix_ns < ?
              OR (locator.observed_at_unix_ns = ? AND (
                    source.source_id < ?
                    OR (source.source_id = ? AND (
                         locator.event_id < ? COLLATE BINARY
                         OR (locator.event_id = ? COLLATE BINARY AND locator.revision < ?)
                    ))
              )))"
            .into(),
        );
        let time = i64::try_from(before.observed_at_unix_ns)
            .map_err(|_| TieredHistoryError::Invalid("cursor timestamp"))?;
        bindings.extend([
            Value::Integer(time),
            Value::Integer(time),
            Value::Blob(before.harness_id.as_bytes().to_vec()),
            Value::Blob(before.harness_id.as_bytes().to_vec()),
            Value::Text(before.event_id.clone()),
            Value::Text(before.event_id.clone()),
            Value::Integer(i64::from(before.revision)),
        ]);
    }

    let candidate_limit = query
        .budgets
        .max_candidate_keys
        .checked_add(1)
        .ok_or(TieredHistoryError::Invalid("candidate key budget overflow"))?;
    bindings
        .push(Value::Integer(i64::try_from(candidate_limit).map_err(
            |_| TieredHistoryError::Invalid("candidate key budget"),
        )?));
    let sql = format!(
        "WITH owner_input(source_id, session_id) AS (VALUES {}),
              authorized(source_id, session_id) AS (
                  SELECT DISTINCT source_id, session_id FROM owner_input
              )
         SELECT locator.source_key, source.source_id, locator.session_id,
                locator.event_id, locator.revision, locator.observed_at_unix_ns,
                locator.worker_id, locator.turn_id, locator.state,
                locator.block_id, locator.record_ordinal
         FROM agenturm_v4_observation_locators AS locator
         JOIN agenturm_v2_source_keys AS source
           ON source.source_key=locator.source_key
         JOIN authorized
           ON authorized.source_id=source.source_id
          AND authorized.session_id IS locator.session_id
         WHERE {}
         ORDER BY locator.observed_at_unix_ns DESC,
                  source.source_id DESC,
                  locator.event_id COLLATE BINARY DESC,
                  locator.revision DESC
         LIMIT ?",
        owner_values.join(", "),
        clauses.join(" AND "),
    );
    let mut statement = transaction.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(bindings.iter().cloned()))?;
    let mut candidates = Vec::with_capacity(candidate_limit.min(4096));
    while let Some(row) = rows.next()? {
        let source_key: i64 = row.get(0)?;
        let source_bytes: Vec<u8> = row.get(1)?;
        let source_id = String::from_utf8(source_bytes)
            .map_err(|_| TieredHistoryError::Corrupt("stored source ID is not UTF-8"))?;
        validate_source(&source_id)
            .map_err(|_| TieredHistoryError::Corrupt("stored source ID is invalid"))?;
        let session_id: Option<String> = row.get(2)?;
        let event_id: String = row.get(3)?;
        validate_id(&event_id, MAX_EVENT_ID_BYTES, "stored event ID")
            .map_err(|_| TieredHistoryError::Corrupt("stored event ID is invalid"))?;
        let revision = u32::try_from(row.get::<_, i64>(4)?)
            .map_err(|_| TieredHistoryError::Corrupt("stored revision is invalid"))?;
        let observed_at_unix_ns = u64::try_from(row.get::<_, i64>(5)?)
            .map_err(|_| TieredHistoryError::Corrupt("stored timestamp is invalid"))?;
        let worker_id: Option<String> = row.get(6)?;
        let turn_id: Option<String> = row.get(7)?;
        let state = match row.get::<_, String>(8)?.as_str() {
            "hot" => CandidateState::Hot,
            "archive" => CandidateState::Archive,
            _ => return Err(TieredHistoryError::Corrupt("unknown locator state")),
        };
        let block_id: Option<i64> = row.get(9)?;
        let record_ordinal = row
            .get::<_, Option<i64>>(10)?
            .map(|value| {
                u8::try_from(value)
                    .map_err(|_| TieredHistoryError::Corrupt("stored archive ordinal is invalid"))
            })
            .transpose()?;
        if state == CandidateState::Archive && (block_id.is_none() || record_ordinal.is_none()) {
            return Err(TieredHistoryError::Corrupt(
                "archived locator target is incomplete",
            ));
        }
        if state == CandidateState::Hot && (block_id.is_some() || record_ordinal.is_some()) {
            return Err(TieredHistoryError::Corrupt(
                "hot locator unexpectedly carries archive target",
            ));
        }
        candidates.push(Candidate {
            source_key,
            source_id,
            session_id,
            event_id,
            revision,
            history_sequence: None,
            observed_at_unix_ns,
            worker_id,
            turn_id,
            state,
            block_id,
            record_ordinal,
        });
    }
    let overflow = candidates.len() > query.budgets.max_candidate_keys;
    Ok((candidates, overflow))
}

fn resolve_candidate_locator(
    transaction: &Transaction<'_>,
    candidate: &Candidate,
    watermark: i64,
) -> Result<ObservationLocator, TieredHistoryError> {
    let watermark = u64::try_from(watermark)
        .map_err(|_| TieredHistoryError::Corrupt("snapshot watermark is invalid"))?;
    let locator = evidence_locator::lookup_locator_in(
        transaction,
        candidate.source_key,
        candidate.session_id.as_deref(),
        &candidate.event_id,
        candidate.revision,
        Some(watermark),
        candidate.worker_id.as_deref(),
        candidate.turn_id.as_deref(),
    )?
    .ok_or(TieredHistoryError::Corrupt(
        "selected locator disappeared inside the read snapshot",
    ))?;
    if locator.observed_at_unix_ns != candidate.observed_at_unix_ns
        || locator.session_id != candidate.session_id
        || locator.worker_id != candidate.worker_id
        || locator.turn_id != candidate.turn_id
    {
        return Err(TieredHistoryError::Corrupt(
            "selected locator metadata changed inside the read snapshot",
        ));
    }
    let state_matches = matches!(
        (&locator.state, candidate.state),
        (LocatorState::Hot, CandidateState::Hot)
            | (LocatorState::Archive { .. }, CandidateState::Archive)
    );
    if !state_matches {
        return Err(TieredHistoryError::Corrupt(
            "selected locator tier changed inside the read snapshot",
        ));
    }
    if let LocatorState::Archive {
        block_id,
        record_ordinal,
        ..
    } = locator.state
        && (Some(block_id) != candidate.block_id
            || Some(record_ordinal) != candidate.record_ordinal)
    {
        return Err(TieredHistoryError::Corrupt(
            "selected locator archive target changed inside the read snapshot",
        ));
    }
    Ok(locator)
}

fn resolve_candidate_locator_v5(
    transaction: &Transaction<'_>,
    candidate: &Candidate,
    watermark: i64,
    budget: StatementVmBudget<'_, '_>,
) -> Result<ObservationLocator, TieredHistoryError> {
    let watermark = u64::try_from(watermark)
        .map_err(|_| TieredHistoryError::Corrupt("snapshot watermark is invalid"))?;
    let locator = evidence_locator::lookup_locator_v5_in(
        transaction,
        candidate.source_key,
        candidate.session_id.as_deref(),
        &candidate.event_id,
        candidate.revision,
        Some(watermark),
        candidate.worker_id.as_deref(),
        candidate.turn_id.as_deref(),
        budget,
    )?
    .ok_or(TieredHistoryError::Corrupt(
        "selected V5 locator disappeared inside the read snapshot",
    ))?;
    if locator.observed_at_unix_ns != candidate.observed_at_unix_ns
        || locator.session_id != candidate.session_id
        || locator.worker_id != candidate.worker_id
        || locator.turn_id != candidate.turn_id
    {
        return Err(TieredHistoryError::Corrupt(
            "selected V5 locator metadata changed inside the read snapshot",
        ));
    }
    let state_matches = matches!(
        (&locator.state, candidate.state),
        (LocatorState::Hot, CandidateState::Hot)
            | (LocatorState::Archive { .. }, CandidateState::Archive)
    );
    if !state_matches {
        return Err(TieredHistoryError::Corrupt(
            "selected V5 locator tier changed inside the read snapshot",
        ));
    }
    if let LocatorState::Archive {
        block_id,
        record_ordinal,
        ..
    } = locator.state
        && (Some(block_id) != candidate.block_id
            || Some(record_ordinal) != candidate.record_ordinal)
    {
        return Err(TieredHistoryError::Corrupt(
            "selected V5 locator archive target changed inside the read snapshot",
        ));
    }
    Ok(locator)
}

fn hydrate_hot(
    transaction: &Transaction<'_>,
    candidate: &Candidate,
    locator: &ObservationLocator,
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<Observation, TieredHistoryError> {
    let row: Option<HotRow> = transaction
        .query_row(
            "SELECT observation.scope, observation.session_key, session.session_id,
                    observation.worker_id, observation.turn_id, observation.operation_id,
                    observation.observed_at_unix_ns,
                    length(CAST(observation.kind_json AS BLOB)), observation.kind_json,
                    observation.kind_code, observation.state_code,
                    observation.history_sequence, observation.event_digest
             FROM agenturm_observations AS observation
             LEFT JOIN agenturm_v2_session_keys AS session
               ON session.session_key=observation.session_key
              AND session.source_key=observation.source_key
             WHERE observation.source_key=?1
               AND observation.event_id=?2 COLLATE BINARY
               AND observation.revision=?3
               AND observation.history_sequence<=?4",
            params![
                candidate.source_key,
                candidate.event_id,
                i64::from(candidate.revision),
                i64::try_from(locator.history_sequence)
                    .map_err(|_| TieredHistoryError::Corrupt("locator sequence is out of range"))?,
            ],
            |row| {
                Ok(HotRow {
                    scope: row.get(0)?,
                    session_key: row.get(1)?,
                    session_bytes: row.get(2)?,
                    worker_id: row.get(3)?,
                    turn_id: row.get(4)?,
                    operation_id: row.get(5)?,
                    observed_at: row.get(6)?,
                    kind_length: row.get(7)?,
                    kind_json: row.get(8)?,
                    kind_code: row.get(9)?,
                    state_code: row.get(10)?,
                    history_sequence: row.get(11)?,
                    event_digest: row.get(12)?,
                })
            },
        )
        .optional()?;
    if budget.is_some_and(|budget| budget.exceeded()) {
        return Err(TieredHistoryError::StatementBudgetExceeded);
    }
    let row = row.ok_or(TieredHistoryError::Corrupt(
        "selected hot locator has no retained observation row",
    ))?;
    let session_id = decode_hot_session(row.session_key, row.session_bytes)?;
    if row.history_sequence < 0
        || u64::try_from(row.history_sequence).ok() != Some(locator.history_sequence)
        || row.event_digest.as_slice() != locator.event_digest
        || row.scope == "session" && session_id.as_deref() != locator.session_id.as_deref()
        || row.worker_id.as_deref() != locator.worker_id.as_deref()
        || row.turn_id.as_deref() != locator.turn_id.as_deref()
        || row.operation_id.as_deref() != locator.operation_id.as_deref()
        || u64::try_from(row.observed_at).ok() != Some(locator.observed_at_unix_ns)
    {
        return Err(TieredHistoryError::Corrupt(
            "hot observation metadata differs from its locator",
        ));
    }
    let scope = match row.scope.as_str() {
        "source" if session_id.is_none() => {
            if row.worker_id.is_some() || row.turn_id.is_some() || row.operation_id.is_some() {
                return Err(TieredHistoryError::Corrupt(
                    "source-scoped observation carries session identity",
                ));
            }
            ObservationScope::Source
        }
        "session" if session_id.is_some() => ObservationScope::Session,
        "source" | "session" => {
            return Err(TieredHistoryError::Corrupt(
                "observation scope differs from session identity",
            ));
        }
        _ => return Err(TieredHistoryError::Corrupt("unknown observation scope")),
    };
    if row.kind_length < 0 {
        return Err(TieredHistoryError::Corrupt(
            "stored observation kind length is invalid",
        ));
    }
    let kind_length = usize::try_from(row.kind_length)
        .map_err(|_| TieredHistoryError::Corrupt("kind length is invalid"))?;
    if kind_length > MAX_KIND_JSON_BYTES || kind_length != row.kind_json.len() {
        return Err(TieredHistoryError::Corrupt(
            "stored observation kind exceeds its byte bound or has invalid length",
        ));
    }
    let kind = crate::v2_kind::decode_kind_fields(row.kind_code, row.state_code, &row.kind_json)
        .map_err(|_| TieredHistoryError::Corrupt("stored observation kind is invalid"))?;
    make_observation(
        &candidate.source_id,
        &candidate.event_id,
        candidate.revision,
        scope,
        session_id,
        row.worker_id,
        row.turn_id,
        row.operation_id,
        locator.observed_at_unix_ns,
        kind,
    )
}

struct HotRow {
    scope: String,
    session_key: Option<i64>,
    session_bytes: Option<Vec<u8>>,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at: i64,
    kind_length: i64,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
    history_sequence: i64,
    event_digest: Vec<u8>,
}

fn decode_hot_session(
    session_key: Option<i64>,
    bytes: Option<Vec<u8>>,
) -> Result<Option<String>, TieredHistoryError> {
    match (session_key, bytes) {
        (None, None) => Ok(None),
        (Some(_), Some(bytes)) => {
            let session_id = String::from_utf8(bytes)
                .map_err(|_| TieredHistoryError::Corrupt("stored session ID is invalid"))?;
            validate_id(&session_id, MAX_SESSION_ID_BYTES, "session ID")
                .map_err(|_| TieredHistoryError::Corrupt("stored session ID is invalid"))?;
            Ok(Some(session_id))
        }
        _ => Err(TieredHistoryError::Corrupt(
            "stored session identity is inconsistent",
        )),
    }
}

fn archive_owner_for_locator(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    query: &TieredHistoryQuery<'_>,
) -> Result<Option<EvidenceOwner>, TieredHistoryError> {
    let source_id = locator_source_id(transaction, locator, None)?;
    let mut saw_scope_mismatch = false;
    for owner in query.authorized_owners.iter().filter(|owner| {
        owner.source_id() == source_id && owner.session_id() == locator.session_id.as_deref()
    }) {
        match evidence_locator::validate_archive_scope_in(
            transaction,
            locator,
            owner.source_id(),
            owner.session_id(),
            owner.access_domain(),
        ) {
            Ok(()) => return Ok(Some(owner.clone())),
            Err(EvidenceLocatorError::ScopeMismatch) => saw_scope_mismatch = true,
            Err(error) => return Err(error.into()),
        }
    }
    if saw_scope_mismatch {
        return Ok(None);
    }
    Err(TieredHistoryError::Corrupt(
        "archived locator has no authorized exact owner",
    ))
}

enum ArchiveOwnerLookup {
    Authorized(EvidenceOwner),
    Denied,
    Budget,
}

#[allow(clippy::too_many_arguments)]
fn archive_owner_for_locator_v5(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    query: &TieredHistoryQuery<'_>,
    work: &mut ReadWork,
    max_locator_work_units: usize,
    max_pager_page_acquisitions: u64,
    pager_scope: &agenturm_sqlite_metrics::PagerPageScope<'_>,
    budget: StatementVmBudget<'_, '_>,
) -> Result<ArchiveOwnerLookup, TieredHistoryError> {
    let source_id = locator_source_id(transaction, locator, Some(budget))?;
    let mut saw_scope_mismatch = false;
    for owner in query.authorized_owners.iter().filter(|owner| {
        owner.source_id() == source_id && owner.session_id() == locator.session_id.as_deref()
    }) {
        if work.locator_work_units >= max_locator_work_units
            || pager_limit_reached(pager_scope, max_pager_page_acquisitions, work)?
            || !charge_probe(work, max_locator_work_units, ProbeKind::Revalidation)
        {
            return Ok(ArchiveOwnerLookup::Budget);
        }
        match evidence_locator::validate_archive_scope_v5_in(
            transaction,
            locator,
            owner.source_id(),
            owner.session_id(),
            owner.access_domain(),
            budget,
        ) {
            Ok(()) => return Ok(ArchiveOwnerLookup::Authorized(owner.clone())),
            Err(EvidenceLocatorError::ScopeMismatch) => saw_scope_mismatch = true,
            Err(error) => return Err(error.into()),
        }
    }
    if saw_scope_mismatch {
        return Ok(ArchiveOwnerLookup::Denied);
    }
    Err(TieredHistoryError::Corrupt(
        "archived V5 locator has no authorized exact owner",
    ))
}

/// Hot rows are authorized by exact source and session; archived rows additionally require the access domain.
fn hot_owner_is_authorized(candidate: &Candidate, query: &TieredHistoryQuery<'_>) -> bool {
    query.authorized_owners.iter().any(|owner| {
        owner.source_id() == candidate.source_id
            && owner.session_id() == candidate.session_id.as_deref()
    })
}

fn locator_source_id(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<String, TieredHistoryError> {
    let bytes: Vec<u8> = transaction.query_row(
        "SELECT source_id FROM agenturm_v2_source_keys WHERE source_key=?1",
        [locator.source_key],
        |row| row.get(0),
    )?;
    if budget.is_some_and(|budget| budget.exceeded()) {
        return Err(TieredHistoryError::StatementBudgetExceeded);
    }
    String::from_utf8(bytes).map_err(|_| TieredHistoryError::Corrupt("stored source ID is invalid"))
}

fn read_block_budget_metadata(
    transaction: &Transaction<'_>,
    block_id: i64,
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<(usize, usize), TieredHistoryError> {
    let row: Option<(i64, i64)> = transaction
        .query_row(
            "SELECT record_count, uncompressed_len
             FROM agenturm_evidence_blocks WHERE block_id=?1",
            [block_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if budget.is_some_and(|budget| budget.exceeded()) {
        return Err(TieredHistoryError::StatementBudgetExceeded);
    }
    let (records, bytes) = row.ok_or(TieredHistoryError::Corrupt(
        "archived locator references a missing block",
    ))?;
    let records = usize::try_from(records)
        .map_err(|_| TieredHistoryError::Corrupt("archive record count is invalid"))?;
    let bytes = usize::try_from(bytes)
        .map_err(|_| TieredHistoryError::Corrupt("archive byte count is invalid"))?;
    if records == 0 || records > 128 || bytes == 0 || bytes > 262_144 {
        return Err(TieredHistoryError::Corrupt(
            "archive block exceeds D02 codec bounds",
        ));
    }
    Ok((records, bytes))
}

fn hydrate_archive(
    locator: &ObservationLocator,
    decoded: &DecodedArchive,
    ordinal: u8,
) -> Result<Observation, TieredHistoryError> {
    let bytes =
        decoded
            .block
            .records
            .get(usize::from(ordinal))
            .ok_or(TieredHistoryError::Corrupt(
                "archive locator ordinal is outside its block",
            ))?;
    evidence_locator::verify_archived_envelope_bytes(locator, bytes)?;
    let envelope = EvidenceEnvelopeV4::decode(bytes)
        .map_err(|error| TieredHistoryError::Evidence(error.to_string()))?;
    if envelope.event_id != locator.event_id
        || envelope.revision != locator.revision
        || envelope.history_sequence != locator.history_sequence
        || envelope.event_digest != locator.event_digest
    {
        return Err(TieredHistoryError::Corrupt(
            "decoded envelope identity differs from its locator",
        ));
    }
    evidence_locator::verify_envelope_metadata(
        locator,
        envelope.operation_id.as_deref(),
        envelope.observed_at_unix_ns,
        envelope.worker_id.as_deref(),
        envelope.turn_id.as_deref(),
    )?;
    if envelope.payload.len() > MAX_KIND_JSON_BYTES {
        return Err(TieredHistoryError::Corrupt(
            "archived observation kind exceeds its byte bound",
        ));
    }
    let kind_json = std::str::from_utf8(&envelope.payload)
        .map_err(|_| TieredHistoryError::Corrupt("archived observation kind is not UTF-8"))?;
    let kind: ObservationKind = serde_json::from_str(kind_json)?;
    let scope = if locator.session_id.is_some() {
        ObservationScope::Session
    } else {
        ObservationScope::Source
    };
    make_observation(
        decoded.owner.source_id(),
        &locator.event_id,
        locator.revision,
        scope,
        locator.session_id.clone(),
        envelope.worker_id,
        envelope.turn_id,
        envelope.operation_id,
        envelope.observed_at_unix_ns,
        kind,
    )
}

#[allow(clippy::too_many_arguments)]
fn make_observation(
    source_id: &str,
    event_id: &str,
    revision: u32,
    scope: ObservationScope,
    session_id: Option<String>,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at_unix_ns: u64,
    kind: ObservationKind,
) -> Result<Observation, TieredHistoryError> {
    let harness_id = ExtensionId::parse(source_id.to_owned())
        .map_err(|_| TieredHistoryError::Corrupt("stored source ID is invalid"))?;
    Ok(Observation {
        harness_id,
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope,
            session_id,
            worker_id,
            turn_id,
            operation_id,
        },
        observed_at_unix_ns,
        kind,
    })
}

fn position_for(candidate: &Candidate, snapshot_id: ReadSnapshot) -> ObservationPosition {
    ObservationPosition {
        observed_at_unix_ns: candidate.observed_at_unix_ns,
        harness_id: candidate.source_id.clone(),
        event_id: candidate.event_id.clone(),
        revision: candidate.revision,
        snapshot_id,
    }
}

fn compare_candidates(left: &Candidate, right: &Candidate) -> Ordering {
    left.observed_at_unix_ns
        .cmp(&right.observed_at_unix_ns)
        .then_with(|| left.source_id.as_bytes().cmp(right.source_id.as_bytes()))
        .then_with(|| left.event_id.as_bytes().cmp(right.event_id.as_bytes()))
        .then_with(|| left.revision.cmp(&right.revision))
}
