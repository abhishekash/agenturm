//! Bounded, exact reader over compact hot observations and archived v4 records.
//!
//! The caller resolves the compact snapshot and owns the read transaction. It
//! passes that resolved watermark into [`query_in`], keeping locator selection,
//! hot hydration, archive hydration, and cursor construction inside the same
//! SQLite read fence. The source/time ordering deliberately uses a bounded SQL
//! result until the schema owner installs the per-source locator time index;
//! this bounds candidate materialization and archive decoding, not SQLite's
//! work to order the candidates.
//!
//! Authorization is tier-specific: hot observations require an exact source
//! and session owner match; archived observations additionally require the
//! owner's access domain to match before their block can be read.

#![allow(dead_code)]

use crate::evidence_blocks::{
    EvidenceBlockError, EvidenceOwner, StoredEvidenceBlock, read_evidence_block_by_id_in,
};
use crate::evidence_envelope::EvidenceEnvelopeV4;
use crate::evidence_locator::{self, EvidenceLocatorError, LocatorState, ObservationLocator};
use agenturm_kernel::{
    ExtensionId, MAX_DURABLE_SNAPSHOT_OBSERVATIONS, Observation, ObservationIdentity,
    ObservationKind, ObservationPage, ObservationPosition, ObservationScope, ReadSnapshot,
};
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, Transaction, params, params_from_iter};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};

const MAX_SOURCE_ID_BYTES: usize = 96;
const MAX_EVENT_ID_BYTES: usize = 256;
const MAX_SESSION_ID_BYTES: usize = 512;
const MAX_IDENTITY_ID_BYTES: usize = 512;
const MAX_KIND_JSON_BYTES: usize = 128 * 1024;
const DEFAULT_CANDIDATE_KEYS: usize = 4096;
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
}

impl Default for ReadBudgets {
    fn default() -> Self {
        Self {
            max_decoded_records: 512,
            max_decoded_bytes: 1024 * 1024,
            max_block_reads: 8,
            max_candidate_keys: DEFAULT_CANDIDATE_KEYS,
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
    /// No row was returned because the bounded reader could not establish
    /// complete coverage. Reissue at the same resolved snapshot, using this
    /// exclusive cursor (or the original `before` when it is `None`) and a
    /// larger budget.
    Incomplete {
        snapshot_id: ReadSnapshot,
        before: Option<ObservationPosition>,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ReadWork {
    pub(crate) candidate_keys: usize,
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
    Sqlite(rusqlite::Error),
    Evidence(String),
    Serialization(serde_json::Error),
}

impl Display for TieredHistoryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(formatter, "invalid tiered history query: {message}"),
            Self::Corrupt(message) => write!(formatter, "corrupt tiered history: {message}"),
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::Evidence(message) => write!(formatter, "invalid archived evidence: {message}"),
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
        Self::Evidence(error.to_string())
    }
}

impl From<EvidenceLocatorError> for TieredHistoryError {
    fn from(error: EvidenceLocatorError) -> Self {
        Self::Evidence(error.to_string())
    }
}

#[derive(Clone, Debug)]
struct Candidate {
    source_key: i64,
    source_id: String,
    session_id: Option<String>,
    event_id: String,
    revision: u32,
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
                hydrate_hot(transaction, &candidate, &locator)?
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
                        read_block_budget_metadata(transaction, block_id)?;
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

fn hydrate_hot(
    transaction: &Transaction<'_>,
    candidate: &Candidate,
    locator: &ObservationLocator,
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
    let source_id = locator_source_id(transaction, locator)?;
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
) -> Result<String, TieredHistoryError> {
    let bytes: Vec<u8> = transaction.query_row(
        "SELECT source_id FROM agenturm_v2_source_keys WHERE source_key=?1",
        [locator.source_key],
        |row| row.get(0),
    )?;
    String::from_utf8(bytes).map_err(|_| TieredHistoryError::Corrupt("stored source ID is invalid"))
}

fn read_block_budget_metadata(
    transaction: &Transaction<'_>,
    block_id: i64,
) -> Result<(usize, usize), TieredHistoryError> {
    let row: Option<(i64, i64)> = transaction
        .query_row(
            "SELECT record_count, uncompressed_len
             FROM agenturm_evidence_blocks WHERE block_id=?1",
            [block_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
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
