//! Candidate compact usage-history projection (see `v2_projections`).

#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::{
    MAX_KIND_JSON_BYTES, ProjectionReadWork, decode_observation_kind, decode_stored_session,
    decode_stored_source, lookup_session_key, lookup_source_key, lookup_source_record,
    read_retention_cutoff, read_source_dictionary_page, resolve_snapshot, with_read_fence,
};
use crate::usage_history::{
    ActivityLogTotals, CombinedUsageTotals, MAX_USAGE_COST_CURRENCIES, TraceUsageTotals,
    USAGE_DAYS, UsageCurrencyTotal, UsageDay, UsageHistoryPage, UsageHistoryQuery, UsageTotals,
};
use crate::{MAX_SESSION_KEY_BYTES, Result, StoreError, validate_identifier};
use agenturm_kernel::{
    ExtensionId, ObservationKind as KernelObservationKind, ReportedCost, SpanTokenUsage, TraceSpan,
    TraceStatus,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};

const DAY_NS: u64 = 86_400_000_000_000;
const MAX_USAGE_ROWS: usize = 16_384;
const MAX_USAGE_SCAN_ROWS: usize = 65_536;
const MAX_USAGE_SOURCES: usize = 256;
const MAX_TRACES: usize = 2_048;
const MAX_MEMBERS: usize = 16_384;
const MAX_PER_TRACE: usize = 1_024;
const MAX_TRACE_LOOKUP_SCAN_ROWS: usize = MAX_MEMBERS;
const MAX_LOGS: usize = 8_192;
const MAX_LOG_SCAN_ROWS: usize = 16_384;
const MAX_LOG_ANCHOR_SCAN_ROWS: usize = 16_384;
pub(super) const MAX_STRUCTURAL_SCAN_ROWS: usize = 16_384;
const USAGE_CANDIDATE_PAGE_ROWS: usize = 64;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct UsageProjectionWork {
    pub(super) source_rows_read: usize,
    pub(super) raw_usage_candidates: usize,
    pub(super) raw_usage_pages: usize,
    pub(super) raw_usage_empty_pages: usize,
    pub(super) structural_candidates: usize,
    pub(super) scope_anchor_candidates: usize,
    pub(super) trace_member_candidates: usize,
    pub(super) activity_log_candidates: usize,
    pub(super) activity_log_rows_examined: usize,
    pub(super) sqlite_vm_steps: usize,
    pub(super) raw_usage_vm_steps: usize,
    pub(super) structural_vm_steps: usize,
    pub(super) scope_anchor_vm_steps: usize,
    pub(super) trace_member_vm_steps: usize,
    pub(super) activity_log_vm_steps: usize,
}

fn record_vm_steps(statement: &rusqlite::Statement<'_>, work: &mut UsageProjectionWork) -> usize {
    let steps = statement
        .reset_status(rusqlite::StatementStatus::VmStep)
        .max(0) as usize;
    work.sqlite_vm_steps = work.sqlite_vm_steps.saturating_add(steps);
    steps
}

#[derive(Clone, Copy, Default)]
struct Counters {
    reports: usize,
    sums: [Option<u128>; 6],
}

impl Counters {
    fn add(&mut self, values: [Option<u64>; 6]) {
        self.reports += 1;
        for (sum, value) in self.sums.iter_mut().zip(values) {
            if let Some(value) = value {
                *sum.get_or_insert(0) += u128::from(value);
            }
        }
    }

    fn absorb(&mut self, other: &Self) {
        self.reports += other.reports;
        for (sum, value) in self.sums.iter_mut().zip(other.sums) {
            if let Some(value) = value {
                *sum.get_or_insert(0) += value;
            }
        }
    }

    fn totals(self) -> UsageTotals {
        let [
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_output_tokens,
            total_tokens,
        ] = self.sums.map(|value| value.map(|value| value.to_string()));
        UsageTotals {
            reports: self.reports,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_output_tokens,
            total_tokens,
        }
    }
}

#[derive(Default)]
struct CostCounters {
    amounts: BTreeMap<String, (u128, usize)>,
}

impl CostCounters {
    fn add(&mut self, currency: &str, nanounits: u64) {
        let totals = self.amounts.entry(currency.to_owned()).or_default();
        totals.0 += u128::from(nanounits);
        totals.1 += 1;
    }

    fn totals(self) -> (Vec<UsageCurrencyTotal>, bool) {
        let truncated = self.amounts.len() > MAX_USAGE_COST_CURRENCIES;
        let costs = self
            .amounts
            .into_iter()
            .take(MAX_USAGE_COST_CURRENCIES)
            .map(|(currency, (amount, reports))| UsageCurrencyTotal {
                currency,
                nanounits: amount.to_string(),
                reports,
            })
            .collect();
        (costs, truncated)
    }
}

#[derive(Default)]
struct NativeEvidence {
    rows: BTreeMap<(String, String), (Counters, usize)>,
}

impl NativeEvidence {
    fn record(&mut self, source: &str, session: Option<&str>, values: [Option<u64>; 6]) {
        let entry = self
            .rows
            .entry((source.to_owned(), session.unwrap_or("").to_owned()))
            .or_default();
        entry.0.add(values);
        entry.1 += 1;
    }
}

#[derive(Default)]
struct DayCounters {
    native: Counters,
    span: Counters,
    native_rows: NativeEvidence,
}

#[derive(Default)]
struct DayCombined {
    tokens: Counters,
    costs: CostCounters,
    excluded: usize,
    claims: BTreeSet<(String, String)>,
}

#[derive(Default)]
struct DayTraceReports {
    traces: usize,
    reported_error_traces: usize,
    partial_traces: usize,
    traces_missing_exact_cost: usize,
    tokens: Counters,
    costs: CostCounters,
}

impl DayTraceReports {
    fn totals(self) -> TraceUsageTotals {
        let (costs, cost_currencies_truncated) = self.costs.totals();
        TraceUsageTotals {
            traces: self.traces,
            reported_error_traces: self.reported_error_traces,
            partial_traces: self.partial_traces,
            traces_missing_exact_cost: self.traces_missing_exact_cost,
            tokens: self.tokens.totals(),
            costs,
            cost_currencies_truncated,
        }
    }
}

#[derive(Default)]
struct DayLogReports {
    count: usize,
    errors: usize,
    tokens: Counters,
    costs: CostCounters,
}

impl DayLogReports {
    fn totals(self) -> Option<ActivityLogTotals> {
        if self.count == 0 {
            return None;
        }
        let (costs, cost_currencies_truncated) = self.costs.totals();
        Some(ActivityLogTotals {
            logs: self.count,
            reported_errors: self.errors,
            tokens: self.tokens.totals(),
            costs,
            cost_currencies_truncated,
        })
    }
}

struct DailyTelemetry {
    traces: [DayTraceReports; USAGE_DAYS],
    logs: [DayLogReports; USAGE_DAYS],
    combined: [DayCombined; USAGE_DAYS],
    partial_before_day: Option<usize>,
    membership_limited: bool,
}

#[derive(Clone)]
struct UsageStream {
    source_key: i64,
    source_id: String,
    session_key: Option<i64>,
}

fn enumerate_streams(
    connection: &Connection,
    query: &UsageHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    work: &mut UsageProjectionWork,
) -> Result<(Vec<UsageStream>, bool)> {
    let mut source_scan_limited = false;
    let mut source_candidates = 0usize;
    let mut records = Vec::<(i64, String)>::new();
    let mut seen_sources = BTreeSet::<String>::new();
    if let Some(source) = query.source_id.as_ref() {
        work.source_rows_read += 1;
        let Some((source_key, bytes)) = lookup_source_record(connection, source.as_str())? else {
            return Ok((Vec::new(), false));
        };
        let source_id = decode_stored_source(bytes)?;
        if source_id != source.as_str() {
            return Err(StoreError::Invalid("stored source ID is invalid"));
        }
        source_candidates += 1;
        seen_sources.insert(source_id.clone());
        records.push((source_key, source_id));
    }
    if query.source_id.is_some() && query.session_id.is_none() {
        let streams = records
            .into_iter()
            .map(|(source_key, source_id)| UsageStream {
                source_key,
                source_id,
                session_key: None,
            })
            .collect();
        return Ok((streams, false));
    }
    if let Some(allowed) = allowed_sources {
        for source in allowed {
            if seen_sources.contains(source.as_str()) {
                continue;
            }
            if source_candidates == MAX_USAGE_SOURCES {
                source_scan_limited = true;
                break;
            }
            source_candidates += 1;
            work.source_rows_read += 1;
            let Some((source_key, bytes)) = lookup_source_record(connection, source.as_str())?
            else {
                continue;
            };
            let source_id = decode_stored_source(bytes)?;
            if source_id != source.as_str() {
                return Err(StoreError::Invalid("stored source ID is invalid"));
            }
            seen_sources.insert(source_id.clone());
            records.push((source_key, source_id));
        }
    } else {
        let mut boundary: Option<Vec<u8>> = None;
        loop {
            let mut page_work = ProjectionReadWork::default();
            let rows =
                read_source_dictionary_page(connection, boundary.as_deref(), &mut page_work)?;
            work.source_rows_read += page_work.source_metadata_rows;
            if rows.is_empty() {
                break;
            }
            let count = rows.len();
            let last_boundary = rows.last().map(|(_, bytes)| bytes.clone());
            for (source_key, bytes) in rows {
                let source_id = decode_stored_source(bytes)?;
                if seen_sources.contains(&source_id) {
                    continue;
                }
                if source_candidates == MAX_USAGE_SOURCES {
                    source_scan_limited = true;
                    break;
                }
                source_candidates += 1;
                seen_sources.insert(source_id.clone());
                records.push((source_key, source_id));
            }
            if source_scan_limited {
                break;
            }
            if count < v2_indexes_page() {
                break;
            }
            boundary = last_boundary;
        }
    }
    records.sort_by(|left, right| right.1.as_bytes().cmp(left.1.as_bytes()));
    let mut streams = Vec::with_capacity(records.len());
    for (source_key, source_id) in records {
        let session_key = if let Some(session_id) = query.session_id.as_deref() {
            match lookup_session_key(connection, source_key, session_id)? {
                Some(key) => Some(key),
                None => continue,
            }
        } else {
            None
        };
        streams.push(UsageStream {
            source_key,
            source_id,
            session_key,
        });
    }
    Ok((streams, source_scan_limited))
}

fn v2_indexes_page() -> usize {
    crate::v2_indexes::SOURCE_METADATA_PAGE_ROWS
}

struct ScopeFilter {
    source_filter: Option<String>,
    native_source_key: Option<i64>,
    native_session_key: Option<i64>,
}

#[derive(Default)]
struct ScopeAnchors {
    loaded: bool,
    scan_limited: bool,
    has_any: bool,
    turn_workers: BTreeSet<(String, Option<String>)>,
}

impl ScopeAnchors {
    fn matches(&self, turn_id: Option<&str>, worker_id: Option<&str>) -> bool {
        match turn_id {
            None => self.has_any,
            Some(turn_id) => self
                .turn_workers
                .contains(&(turn_id.to_owned(), worker_id.map(str::to_owned))),
        }
    }
}

impl ScopeFilter {
    fn new(connection: &Connection, query: &UsageHistoryQuery) -> Result<Self> {
        let Some(source) = query.source_id.as_ref() else {
            return Ok(Self {
                source_filter: None,
                native_source_key: None,
                native_session_key: None,
            });
        };
        let native_source_key = lookup_source_key(connection, source.as_str())?;
        let native_session_key = match (native_source_key, query.session_id.as_deref()) {
            (Some(source_key), Some(session_id)) => {
                lookup_session_key(connection, source_key, session_id)?
            }
            _ => None,
        };
        Ok(Self {
            source_filter: Some(source.as_str().to_owned()),
            native_source_key,
            native_session_key,
        })
    }
}

/// Read the native anchor scope once through the compact session index. The
/// raw candidate limit bounds work even when most rows are trace spans or are
/// newer than the caller's pinned watermark; only admitted anchor evidence is
/// retained in memory.
fn query_scope_anchors(
    connection: &Connection,
    scope: &ScopeFilter,
    watermark: i64,
    scan_budget: usize,
    work: &mut UsageProjectionWork,
) -> Result<(ScopeAnchors, bool)> {
    let (Some(source_key), Some(session_key)) = (scope.native_source_key, scope.native_session_key)
    else {
        return Ok((ScopeAnchors::default(), false));
    };
    let limit = i64::try_from(scan_budget.saturating_add(1))
        .map_err(|_| StoreError::Invalid("trace anchor scan limit is invalid"))?;
    let mut statement = connection.prepare(
        "SELECT scope, history_sequence, kind_code, turn_id, worker_id
         FROM agenturm_observations INDEXED BY agenturm_observations_by_session
         WHERE session_key = ?1 AND source_key = ?2
         LIMIT ?3",
    )?;
    let mut rows = statement.query(params![session_key, source_key, limit])?;
    let mut anchors = ScopeAnchors::default();
    let mut candidates = 0usize;
    while let Some(row) = rows.next()? {
        candidates = candidates.saturating_add(1);
        if candidates > scan_budget {
            break;
        }
        let anchor_scope: String = row.get(0)?;
        let sequence: i64 = row.get(1)?;
        let kind_code: i64 = row.get(2)?;
        if anchor_scope != "session" || sequence > watermark || kind_code == 26 {
            continue;
        }
        anchors.has_any = true;
        let turn_id: Option<String> = row.get(3)?;
        if let Some(turn_id) = turn_id {
            anchors
                .turn_workers
                .insert((turn_id, row.get::<_, Option<String>>(4)?));
        }
    }
    drop(rows);
    work.scope_anchor_vm_steps = work
        .scope_anchor_vm_steps
        .saturating_add(record_vm_steps(&statement, work));
    work.scope_anchor_candidates = work.scope_anchor_candidates.saturating_add(candidates);
    let scan_limited = candidates > scan_budget;
    anchors.loaded = true;
    anchors.scan_limited = scan_limited;
    Ok((anchors, scan_limited))
}

struct UsageMergeItem {
    source_key: i64,
    source_id: String,
    event_id: String,
    revision: u32,
    observed_at_unix_ns: u64,
    stream_index: usize,
    raw: Option<RawUsageRow>,
}

impl Ord for UsageMergeItem {
    fn cmp(&self, other: &Self) -> Ordering {
        self.observed_at_unix_ns
            .cmp(&other.observed_at_unix_ns)
            .then_with(|| self.source_id.as_bytes().cmp(other.source_id.as_bytes()))
            .then_with(|| self.event_id.as_bytes().cmp(other.event_id.as_bytes()))
            .then_with(|| self.revision.cmp(&other.revision))
            .then_with(|| self.stream_index.cmp(&other.stream_index))
    }
}

impl PartialOrd for UsageMergeItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for UsageMergeItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for UsageMergeItem {}

struct RawUsageRow {
    session: Option<String>,
    session_key: Option<i64>,
    kind: KernelObservationKind,
    current: bool,
    anchor: bool,
}

struct UsageStreamState {
    stream: UsageStream,
    cursor: Option<(i64, String, i64)>,
    page: VecDeque<UsageMergeItem>,
}

fn read_usage_page(
    connection: &Connection,
    stream: &UsageStream,
    stream_index: usize,
    first: u64,
    cutoff: u64,
    end: u64,
    watermark: i64,
    scope: &ScopeFilter,
    cursor: Option<(i64, &str, i64)>,
    limit: usize,
    work: &mut UsageProjectionWork,
) -> Result<Vec<UsageMergeItem>> {
    let lower = first.max(cutoff);
    let mut bindings = vec![
        Value::Integer(stream.source_key),
        Value::Integer(lower as i64),
        Value::Integer(end as i64),
        Value::Integer(watermark),
        Value::Text(stream.source_id.clone()),
    ];
    let anchor_expression = match scope.source_filter.as_deref() {
        None => "1".to_owned(),
        Some(source_id) if source_id == stream.source_id => "1".to_owned(),
        Some(_) if scope.native_source_key.is_none() || scope.native_session_key.is_none() => {
            "0".to_owned()
        }
        Some(_) => {
            bindings.push(Value::Integer(scope.native_source_key.unwrap_or(0)));
            bindings.push(Value::Integer(scope.native_session_key.unwrap_or(0)));
            "EXISTS (
                 SELECT 1 FROM agenturm_observations AS anchor
                 WHERE anchor.source_key = ?6 AND anchor.session_key = ?7
                   AND anchor.scope = 'session' AND anchor.history_sequence <= ?4
                   AND anchor.kind_code <> 26
                   AND (o.turn_id IS NULL OR (anchor.turn_id = o.turn_id
                        AND anchor.worker_id IS o.worker_id))
             )"
            .to_owned()
        }
    };
    let cursor_filter = if let Some((observed_at, event_id, revision)) = cursor {
        let next = bindings.len() + 1;
        bindings.push(Value::Integer(observed_at));
        bindings.push(Value::Text(event_id.to_owned()));
        bindings.push(Value::Integer(revision));
        format!(
            "AND o.observed_at_unix_ns <= ?{next}
             AND (o.observed_at_unix_ns < ?{next}
                  OR (o.observed_at_unix_ns = ?{next}
                      AND (o.event_id < ?{} OR
                           (o.event_id = ?{} AND o.revision < ?{}))))",
            next + 1,
            next + 1,
            next + 2,
        )
    } else {
        String::new()
    };
    bindings.push(Value::Integer(
        i64::try_from(limit).map_err(|_| StoreError::Invalid("usage page limit is invalid"))?,
    ));
    let limit_ph = bindings.len();
    let sql = format!(
        "SELECT o.event_id, o.revision, o.observed_at_unix_ns,
                ss.session_id, o.session_key, o.history_sequence,
                length(CAST(o.kind_json AS BLOB)), o.kind_json, o.kind_code, o.state_code,
                NOT EXISTS (
                    SELECT 1 FROM agenturm_observations AS newer
                    WHERE newer.source_key = o.source_key AND newer.event_id = o.event_id
                      AND newer.revision > o.revision AND newer.history_sequence <= ?4
                    UNION ALL
                    SELECT 1 FROM agenturm_retired_observations AS retired
                    WHERE retired.source_id = ?5 AND retired.event_id = o.event_id
                      AND retired.revision > o.revision
                ),
                {anchor_expression}
         FROM agenturm_observations AS o INDEXED BY agenturm_usage_history_by_source_time
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE o.source_key = ?1 AND o.kind_code IN (23, 28)
           AND o.observed_at_unix_ns >= ?2 AND o.observed_at_unix_ns < ?3
           {cursor_filter}
         ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
         LIMIT ?{limit_ph}"
    );
    let mut statement = connection.prepare_cached(&sql)?;
    let mut rows = statement.query(params_from_iter(bindings.iter().cloned()))?;
    let mut page = Vec::new();
    while let Some(row) = rows.next()? {
        let event_id: String = row.get(0)?;
        let revision: i64 = row.get(1)?;
        let observed_at: i64 = row.get(2)?;
        let session_bytes: Option<Vec<u8>> = row.get(3)?;
        let session_key: Option<i64> = row.get(4)?;
        let history_sequence: i64 = row.get(5)?;
        let kind_length: i64 = row.get(6)?;
        let kind_json: String = row.get(7)?;
        let kind_code: i64 = row.get(8)?;
        let state_code: Option<i64> = row.get(9)?;
        let current: bool = row.get(10)?;
        let anchor: bool = row.get(11)?;
        let observed_at_unix_ns = u64::try_from(observed_at)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        let revision = u32::try_from(revision)
            .map_err(|_| StoreError::Invalid("stored revision is invalid"))?;
        let raw = if history_sequence <= watermark {
            let kind_length = usize::try_from(kind_length)
                .map_err(|_| StoreError::Invalid("stored observation kind length is invalid"))?;
            if kind_length > MAX_KIND_JSON_BYTES {
                return Err(StoreError::Invalid(
                    "stored observation kind exceeds byte limit",
                ));
            }
            if kind_json.len() != kind_length {
                return Err(StoreError::Invalid(
                    "stored observation kind length is invalid",
                ));
            }
            let session = match (session_key, session_bytes) {
                (None, None) => None,
                (Some(_), Some(bytes)) => Some(decode_stored_session(bytes)?),
                _ => {
                    return Err(StoreError::Invalid(
                        "stored observation scope does not match session identity",
                    ));
                }
            };
            Some(RawUsageRow {
                session,
                session_key,
                kind: decode_observation_kind(kind_code, state_code, &kind_json)?,
                current,
                anchor,
            })
        } else {
            None
        };
        page.push(UsageMergeItem {
            source_key: stream.source_key,
            source_id: stream.source_id.clone(),
            event_id,
            revision,
            observed_at_unix_ns,
            stream_index,
            raw,
        });
    }
    drop(rows);
    work.raw_usage_vm_steps = work
        .raw_usage_vm_steps
        .saturating_add(record_vm_steps(&statement, work));
    work.raw_usage_pages = work.raw_usage_pages.saturating_add(1);
    if page.is_empty() {
        work.raw_usage_empty_pages = work.raw_usage_empty_pages.saturating_add(1);
    }
    work.raw_usage_candidates = work.raw_usage_candidates.saturating_add(page.len());
    Ok(page)
}

fn fill_usage_page(
    connection: &Connection,
    state: &mut UsageStreamState,
    stream_index: usize,
    first: u64,
    cutoff: u64,
    end: u64,
    watermark: i64,
    scope: &ScopeFilter,
    scan_budget: usize,
    page_rows: usize,
    work: &mut UsageProjectionWork,
    work_limited: &mut bool,
) -> Result<()> {
    if work.raw_usage_candidates > scan_budget {
        *work_limited = true;
        return Ok(());
    }
    let remaining = scan_budget + 1 - work.raw_usage_candidates;
    let limit = remaining.min(page_rows);
    if limit == 0 {
        *work_limited = true;
        return Ok(());
    }
    let cursor = state
        .cursor
        .as_ref()
        .map(|(time, event, revision)| (*time, event.as_str(), *revision));
    let page = read_usage_page(
        connection,
        &state.stream,
        stream_index,
        first,
        cutoff,
        end,
        watermark,
        scope,
        cursor,
        limit,
        work,
    )?;
    if let Some(last) = page.last() {
        state.cursor = Some((
            i64::try_from(last.observed_at_unix_ns)
                .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?,
            last.event_id.clone(),
            i64::from(last.revision),
        ));
    }
    if work.raw_usage_candidates > scan_budget {
        *work_limited = true;
    }
    state.page = page.into();
    Ok(())
}

fn query_raw_usage(
    connection: &Connection,
    query: &UsageHistoryQuery,
    first: u64,
    cutoff: u64,
    watermark: i64,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    report_limit: usize,
    scan_budget: usize,
    page_rows: usize,
    work: &mut UsageProjectionWork,
) -> Result<([DayCounters; USAGE_DAYS], Option<usize>)> {
    let scope = ScopeFilter::new(connection, query)?;
    let (streams, source_scan_limited) =
        enumerate_streams(connection, query, allowed_sources, work)?;
    let mut states: Vec<UsageStreamState> = streams
        .into_iter()
        .map(|stream| UsageStreamState {
            stream,
            cursor: None,
            page: VecDeque::new(),
        })
        .collect();
    let mut heap = BinaryHeap::<UsageMergeItem>::new();
    let mut work_limited = false;
    for (stream_index, state) in states.iter_mut().enumerate() {
        fill_usage_page(
            connection,
            state,
            stream_index,
            first,
            cutoff,
            query.end_unix_ns,
            watermark,
            &scope,
            scan_budget,
            page_rows,
            work,
            &mut work_limited,
        )?;
        if let Some(item) = state.page.pop_front() {
            heap.push(item);
        }
    }
    let mut counters: [DayCounters; USAGE_DAYS] = std::array::from_fn(|_| DayCounters::default());
    let mut truncated_day = source_scan_limited.then_some(USAGE_DAYS - 1);
    let mut reports = 0usize;
    while let Some(item) = heap.pop() {
        let day = day_index(item.observed_at_unix_ns, first)?;
        if let Some(raw) = item.raw {
            let session_matches = query.session_id.as_deref().is_none_or(|session_id| {
                states[item.stream_index].stream.session_key == raw.session_key
                    && raw.session.as_deref() == Some(session_id)
            });
            let source_matches = scope.source_filter.as_deref().is_none_or(|source_id| {
                states[item.stream_index].stream.source_id == source_id
                    || matches!(
                        &raw.kind,
                        KernelObservationKind::SpanTokenUsage(usage)
                            if raw.anchor
                                && usage.target_source_id.as_deref() == Some(source_id)
                    )
            });
            let is_report = raw.current
                && session_matches
                && source_matches
                && matches!(
                    &raw.kind,
                    KernelObservationKind::Usage { .. } | KernelObservationKind::SpanTokenUsage(_)
                );
            if is_report {
                if reports == report_limit {
                    truncated_day = Some(truncated_day.map_or(day, |prior| prior.max(day)));
                    break;
                }
                reports += 1;
                let bucket = counters.get_mut(day).ok_or(StoreError::Invalid(
                    "usage observation time is outside its bucket",
                ))?;
                add_report(bucket, &item.source_id, raw.session.as_deref(), raw.kind);
            }
        }
        let state = states
            .get_mut(item.stream_index)
            .ok_or(StoreError::Invalid("usage stream state is invalid"))?;
        if state.page.is_empty() && !work_limited {
            fill_usage_page(
                connection,
                state,
                item.stream_index,
                first,
                cutoff,
                query.end_unix_ns,
                watermark,
                &scope,
                scan_budget,
                page_rows,
                work,
                &mut work_limited,
            )?;
        }
        if let Some(next) = state.page.pop_front() {
            heap.push(next);
        }
    }
    if work_limited {
        truncated_day = Some(USAGE_DAYS - 1);
    }
    Ok((counters, truncated_day))
}

fn add_report(
    bucket: &mut DayCounters,
    source: &str,
    session: Option<&str>,
    observation: KernelObservationKind,
) {
    match observation {
        KernelObservationKind::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            total_tokens,
        } => {
            let values = [
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                None,
                total_tokens,
            ];
            bucket.native.add(values);
            bucket.native_rows.record(source, session, values);
        }
        KernelObservationKind::SpanTokenUsage(usage) => bucket.span.add([
            usage.input_tokens,
            usage.output_tokens,
            usage.cache_read_input_tokens,
            usage.cache_write_input_tokens,
            usage.reasoning_output_tokens,
            usage.total_tokens,
        ]),
        _ => {}
    }
}

fn build_combined(
    native: BTreeMap<(String, String), (Counters, usize)>,
    telemetry: DayCombined,
) -> CombinedUsageTotals {
    let DayCombined {
        tokens,
        costs,
        excluded,
        claims,
    } = telemetry;
    let mut tokens = tokens;
    let mut excluded_native = 0;
    for (key, (counters, reports)) in native {
        if claims.contains(&key) {
            excluded_native += reports;
        } else {
            tokens.absorb(&counters);
        }
    }
    let (costs, cost_currencies_truncated) = costs.totals();
    CombinedUsageTotals {
        tokens: tokens.totals(),
        costs,
        cost_currencies_truncated,
        excluded_native_reports: excluded_native,
        excluded_telemetry_reports: excluded,
    }
}

// ---------------------------------------------------------------------------
// Telemetry trace and log cohorts
// ---------------------------------------------------------------------------

struct Classification {
    agent_run: bool,
    reported_error: bool,
}

struct TraceMember {
    span: TraceSpan,
    session: Option<String>,
    classification: Option<Classification>,
    usage: Option<SpanTokenUsage>,
    cost: Option<ReportedCost>,
}

struct MemberNode {
    parent: Option<usize>,
    waiting_children: usize,
    descendants: u8,
}

const FIELDS: usize = 6;
const COST_BIT: u8 = 1 << FIELDS;
const CORE_USAGE: u8 = 0b11;

fn fields_mask(values: &[Option<u64>; FIELDS]) -> u8 {
    values.iter().enumerate().fold(0, |mask, (field, value)| {
        if value.is_some() {
            mask | (1 << field)
        } else {
            mask
        }
    })
}

fn fields(usage: &SpanTokenUsage) -> [Option<u64>; FIELDS] {
    [
        usage.input_tokens,
        usage.output_tokens,
        usage.cache_read_input_tokens,
        usage.cache_write_input_tokens,
        usage.reasoning_output_tokens,
        usage.total_tokens,
    ]
}

fn summarize_trace(
    members: &[TraceMember],
    complete: bool,
    day: &mut DayTraceReports,
    combined: &mut DayCombined,
    native: &NativeEvidence,
) {
    day.traces += 1;
    day.reported_error_traces += usize::from(members.iter().any(|row| {
        row.span.status == TraceStatus::Error
            || row
                .classification
                .as_ref()
                .is_some_and(|value| value.reported_error)
    }));
    let mut partial = !complete || members.iter().any(|row| row.classification.is_none());
    let by_span: BTreeMap<_, _> = members
        .iter()
        .enumerate()
        .map(|(index, row)| (row.span.span_id.as_str(), index))
        .collect();
    let mut nodes: Vec<_> = members
        .iter()
        .map(|row| {
            let parent = row
                .span
                .parent_span_id
                .as_deref()
                .and_then(|id| by_span.get(id).copied());
            partial |= row.span.parent_span_id.is_some() && parent.is_none();
            MemberNode {
                parent,
                waiting_children: 0,
                descendants: 0,
            }
        })
        .collect();
    for index in 0..nodes.len() {
        if let Some(parent) = nodes[index].parent {
            nodes[parent].waiting_children += 1;
        }
    }
    let mut queue: std::collections::VecDeque<_> = nodes
        .iter()
        .enumerate()
        .filter_map(|(index, row)| (row.waiting_children == 0).then_some(index))
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(index) = queue.pop_front() {
        order.push(index);
        if let Some(parent) = nodes[index].parent {
            nodes[parent].waiting_children -= 1;
            if nodes[parent].waiting_children == 0 {
                queue.push_back(parent);
            }
        }
    }
    if order.len() != members.len() || !complete {
        day.partial_traces += 1;
        day.traces_missing_exact_cost += 1;
        return;
    }
    day.partial_traces += usize::from(partial);
    let mut saw_core_usage = false;
    let mut matched_cost = !partial;
    for index in order {
        let member = &members[index];
        if let Some(target) = member
            .usage
            .as_ref()
            .and_then(|usage| usage.target_source_id.as_deref())
            && let Some(session) = member.session.as_deref()
        {
            combined
                .claims
                .insert((target.to_owned(), session.to_owned()));
        }
        let eligible = member
            .classification
            .as_ref()
            .is_some_and(|value| !value.agent_run);
        let mut values = member.usage.as_ref().map_or([None; FIELDS], fields);
        let mut own = 0;
        if eligible {
            for (field, value) in values.iter_mut().enumerate() {
                if value.is_some() {
                    let bit = 1 << field;
                    own |= bit;
                    if nodes[index].descendants & bit != 0 {
                        *value = None;
                    }
                }
            }
            if member.cost.is_some() {
                own |= COST_BIT;
            }
            if values.iter().any(Option::is_some) {
                day.tokens.add(values);
                let overlaps = member
                    .usage
                    .as_ref()
                    .and_then(|usage| usage.target_source_id.as_deref())
                    .zip(member.session.as_deref())
                    .is_some_and(|(target, session)| {
                        native
                            .rows
                            .contains_key(&(target.to_owned(), session.to_owned()))
                    });
                if overlaps {
                    combined.excluded += 1;
                } else {
                    combined.tokens.add(values);
                }
            }
            let chosen_cost = member
                .cost
                .as_ref()
                .filter(|_| nodes[index].descendants & COST_BIT == 0);
            if let Some(cost) = chosen_cost {
                day.costs.add(&cost.currency, cost.nanounits);
                combined.costs.add(&cost.currency, cost.nanounits);
            }
            if own & CORE_USAGE & !nodes[index].descendants != 0 {
                saw_core_usage = true;
                matched_cost &= chosen_cost.is_some();
            }
        }
        if let Some(parent) = nodes[index].parent {
            let descendants = nodes[index].descendants;
            let blockers = if member.classification.is_none() {
                fields_mask(&values) | if member.cost.is_some() { COST_BIT } else { 0 }
            } else {
                0
            };
            nodes[parent].descendants |= descendants | own | blockers;
        }
    }
    day.traces_missing_exact_cost += usize::from(!saw_core_usage || !matched_cost);
}

fn structural_identity_matches(
    stream: &UsageStream,
    query: &UsageHistoryQuery,
    scope: &ScopeFilter,
    anchors: &ScopeAnchors,
    session_key: Option<i64>,
    turn_id: Option<&str>,
    worker_id: Option<&str>,
    target_source_id: Option<&str>,
) -> bool {
    let session_matches = query
        .session_id
        .as_deref()
        .is_none_or(|_| stream.session_key.is_some() && stream.session_key == session_key);
    if !session_matches {
        return false;
    }
    match scope.source_filter.as_deref() {
        None => true,
        Some(source_id) if source_id == stream.source_id => true,
        Some(source_id)
            if target_source_id == Some(source_id)
                && query.session_id.is_some()
                && scope.native_source_key.is_some()
                && scope.native_session_key.is_some() =>
        {
            anchors.matches(turn_id, worker_id)
        }
        Some(_) => false,
    }
}

fn structural_stream_query(
    stream: &UsageStream,
    first: u64,
    cutoff: u64,
    end: u64,
    cursor: Option<(i64, &str, i64)>,
) -> (String, Vec<Value>) {
    let mut bindings = vec![
        Value::Integer(stream.source_key),
        Value::Integer(first.max(cutoff) as i64),
        Value::Integer(end as i64),
    ];
    let cursor_filter = if let Some((observed_at, event_id, revision)) = cursor {
        bindings.push(Value::Integer(observed_at));
        bindings.push(Value::Text(event_id.to_owned()));
        bindings.push(Value::Integer(revision));
        "AND o.observed_at_unix_ns <= ?4
         AND (o.observed_at_unix_ns < ?4
              OR (o.observed_at_unix_ns = ?4
                  AND (o.event_id < ?5 OR
                       (o.event_id = ?5 AND o.revision < ?6))))"
    } else {
        ""
    };
    let sql = format!(
        "SELECT o.event_id, o.revision, o.observed_at_unix_ns,
                o.history_sequence, o.kind_json, o.kind_code, o.state_code,
                o.session_key, o.turn_id, o.worker_id
         FROM agenturm_observations AS o INDEXED BY agenturm_trace_observations_by_source_time
         WHERE o.source_key = ?1 AND o.observed_at_unix_ns >= ?2
           AND o.observed_at_unix_ns < ?3
           AND o.kind_code IN (23, 25, 26) AND o.kind_code = 26
           AND o.scope = 'session' AND o.revision = 0
           {cursor_filter}
         ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
         LIMIT 1"
    );
    (sql, bindings)
}

struct StructuralRow {
    event_id: String,
    revision: u32,
    observed_at_unix_ns: u64,
    history_sequence: i64,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
    session_key: Option<i64>,
    turn_id: Option<String>,
    worker_id: Option<String>,
}

type RawStructuralRow = (
    String,
    i64,
    i64,
    i64,
    String,
    i64,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
);

fn decode_structural_row(
    (
        event_id,
        revision,
        observed_at,
        history_sequence,
        kind_json,
        kind_code,
        state_code,
        session_key,
        turn_id,
        worker_id,
    ): RawStructuralRow,
) -> Result<StructuralRow> {
    Ok(StructuralRow {
        event_id,
        revision: u32::try_from(revision)
            .map_err(|_| StoreError::Invalid("stored revision is invalid"))?,
        observed_at_unix_ns: u64::try_from(observed_at)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?,
        history_sequence,
        kind_json,
        kind_code,
        state_code,
        session_key,
        turn_id,
        worker_id,
    })
}

fn next_structural_row(
    connection: &Connection,
    stream: &UsageStream,
    first: u64,
    cutoff: u64,
    end: u64,
    cursor: Option<(i64, &str, i64)>,
    work: &mut UsageProjectionWork,
) -> Result<Option<StructuralRow>> {
    let (sql, bindings) = structural_stream_query(stream, first, cutoff, end, cursor);
    let mut statement = connection.prepare_cached(&sql)?;
    let row: Option<RawStructuralRow> = statement
        .query_row(params_from_iter(bindings.iter().cloned()), |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
            ))
        })
        .optional()?;
    work.structural_vm_steps = work
        .structural_vm_steps
        .saturating_add(record_vm_steps(&statement, work));
    let Some(row) = row else {
        return Ok(None);
    };
    work.structural_candidates = work.structural_candidates.saturating_add(1);
    Ok(Some(decode_structural_row(row)?))
}

struct TraceCandidate {
    source_key: i64,
    source_id: String,
    event_id: String,
    revision: u32,
    observed_at_unix_ns: u64,
    trace_id: String,
    stream_index: usize,
}

impl Ord for TraceCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.observed_at_unix_ns
            .cmp(&other.observed_at_unix_ns)
            .then_with(|| self.source_id.as_bytes().cmp(other.source_id.as_bytes()))
            .then_with(|| self.event_id.as_bytes().cmp(other.event_id.as_bytes()))
            .then_with(|| self.revision.cmp(&other.revision))
            .then_with(|| self.stream_index.cmp(&other.stream_index))
    }
}

impl PartialOrd for TraceCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for TraceCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for TraceCandidate {}

fn structural_row_matches(
    stream: &UsageStream,
    row: &StructuralRow,
    query: &UsageHistoryQuery,
    scope: &ScopeFilter,
    anchors: &ScopeAnchors,
    watermark: i64,
) -> Result<Option<String>> {
    if row.revision != 0 || row.history_sequence > watermark {
        return Ok(None);
    }
    let kind = decode_observation_kind(row.kind_code, row.state_code, &row.kind_json)?;
    let KernelObservationKind::TraceSpan(span) = kind else {
        return Err(StoreError::Invalid("unexpected retained trace span kind"));
    };
    let canonical_event = format!("otlp:{}:{}", span.trace_id, span.span_id);
    if row.event_id != canonical_event
        || !structural_identity_matches(
            stream,
            query,
            scope,
            anchors,
            row.session_key,
            row.turn_id.as_deref(),
            row.worker_id.as_deref(),
            span.target_source_id.as_deref(),
        )
    {
        return Ok(None);
    }
    Ok(Some(span.trace_id))
}

fn next_matching_structural(
    connection: &Connection,
    stream: &UsageStream,
    first: u64,
    cutoff: u64,
    end: u64,
    watermark: i64,
    query: &UsageHistoryQuery,
    scope: &ScopeFilter,
    anchors: &ScopeAnchors,
    structural_budget: usize,
    cursor: &mut Option<(i64, String, i64)>,
    work: &mut UsageProjectionWork,
    scan_limited: &mut bool,
) -> Result<Option<(String, u32, u64, String)>> {
    loop {
        if work.structural_candidates >= structural_budget {
            *scan_limited = true;
            return Ok(None);
        }
        let borrowed_cursor = cursor
            .as_ref()
            .map(|(time, event, revision)| (*time, event.as_str(), *revision));
        let Some(row) = next_structural_row(
            connection,
            stream,
            first,
            cutoff,
            end,
            borrowed_cursor,
            work,
        )?
        else {
            return Ok(None);
        };
        *cursor = Some((
            i64::try_from(row.observed_at_unix_ns)
                .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?,
            row.event_id.clone(),
            i64::from(row.revision),
        ));
        let Some(trace_id) =
            structural_row_matches(stream, &row, query, scope, anchors, watermark)?
        else {
            continue;
        };
        return Ok(Some((
            row.event_id,
            row.revision,
            row.observed_at_unix_ns,
            trace_id,
        )));
    }
}

fn query_structural_candidates(
    connection: &Connection,
    query: &UsageHistoryQuery,
    first: u64,
    cutoff: u64,
    end: u64,
    watermark: i64,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    work: &mut UsageProjectionWork,
) -> Result<(Vec<TraceCandidate>, Option<u64>, bool, ScopeAnchors)> {
    let scope = ScopeFilter::new(connection, query)?;
    let (streams, source_scan_limited) =
        enumerate_streams(connection, query, allowed_sources, work)?;
    let streams: Vec<UsageStream> = streams
        .into_iter()
        .filter(|stream| stream.source_id.starts_with("otlp."))
        .collect();
    let needs_anchors = streams.iter().any(|stream| {
        scope
            .source_filter
            .as_deref()
            .is_some_and(|source_id| source_id != stream.source_id)
    });
    let (anchors, anchors_limited) = if needs_anchors {
        query_scope_anchors(
            connection,
            &scope,
            watermark,
            MAX_STRUCTURAL_SCAN_ROWS,
            work,
        )?
    } else {
        (ScopeAnchors::default(), false)
    };
    // Anchor rows and structural rows share one bounded scope-scan budget.
    // The +1 probe distinguishes a complete scan from explicit partial
    // coverage without allowing correlated work per span.
    let structural_budget = MAX_STRUCTURAL_SCAN_ROWS
        .saturating_sub(work.scope_anchor_candidates.min(MAX_STRUCTURAL_SCAN_ROWS));
    let mut heap = BinaryHeap::<TraceCandidate>::new();
    let mut active: Vec<UsageStream> = Vec::new();
    let mut cursors = Vec::new();
    let mut scan_limited = anchors_limited || structural_budget == 0;
    for stream in streams {
        let stream_index = active.len();
        active.push(stream.clone());
        cursors.push(None);
        if let Some((event_id, revision, observed_at_unix_ns, trace_id)) = next_matching_structural(
            connection,
            &stream,
            first,
            cutoff,
            end,
            watermark,
            query,
            &scope,
            &anchors,
            structural_budget,
            &mut cursors[stream_index],
            work,
            &mut scan_limited,
        )? {
            heap.push(TraceCandidate {
                source_key: stream.source_key,
                source_id: stream.source_id,
                event_id,
                revision,
                observed_at_unix_ns,
                trace_id,
                stream_index,
            });
        }
    }
    let mut rows = Vec::new();
    let limit = MAX_MEMBERS + 1;
    while rows.len() < limit && !scan_limited {
        let Some(item) = heap.pop() else {
            break;
        };
        let stream_index = item.stream_index;
        let next = next_matching_structural(
            connection,
            &active[stream_index],
            first,
            cutoff,
            end,
            watermark,
            query,
            &scope,
            &anchors,
            structural_budget,
            &mut cursors[stream_index],
            work,
            &mut scan_limited,
        )?;
        rows.push(item);
        if scan_limited {
            break;
        }
        if let Some((event_id, revision, observed_at_unix_ns, trace_id)) = next {
            heap.push(TraceCandidate {
                source_key: active[stream_index].source_key,
                source_id: active[stream_index].source_id.clone(),
                event_id,
                revision,
                observed_at_unix_ns,
                trace_id,
                stream_index,
            });
        }
    }
    let candidates_limited = scan_limited || rows.len() >= limit;
    let cutoff_time = candidates_limited
        .then(|| rows.iter().map(|row| row.observed_at_unix_ns).min())
        .flatten();
    Ok((
        rows,
        cutoff_time,
        source_scan_limited || scan_limited,
        anchors,
    ))
}

#[derive(Clone)]
struct CohortKey {
    source_key: i64,
    source_id: String,
    trace_id: String,
    last: u64,
}

fn trace_exists_later(
    connection: &Connection,
    query: &UsageHistoryQuery,
    scope: &ScopeFilter,
    anchors: &ScopeAnchors,
    stream: &UsageStream,
    trace_id: &str,
    end: u64,
    watermark: i64,
    work: &mut UsageProjectionWork,
) -> Result<(bool, bool)> {
    let scan_budget = MAX_TRACE_LOOKUP_SCAN_ROWS.saturating_sub(work.trace_member_candidates);
    if scan_budget == 0 {
        return Ok((false, true));
    }
    let scan_limit = i64::try_from(scan_budget.saturating_add(1))
        .map_err(|_| StoreError::Invalid("trace lookup scan limit is invalid"))?;
    let mut statement = connection.prepare(
        "SELECT o.event_id, o.revision, o.observed_at_unix_ns,
                o.history_sequence, o.kind_json, o.kind_code, o.state_code,
                o.session_key, o.turn_id, o.worker_id
         FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_trace
         WHERE o.source_key = ?1 AND o.scope = 'session' AND o.kind_code = 26
           AND json_extract(o.kind_json, '$.trace_id') = ?2
         LIMIT ?3",
    )?;
    let mut rows = statement.query(params![stream.source_key, trace_id, scan_limit])?;
    let mut candidates = 0usize;
    let mut exists = false;
    while let Some(row) = rows.next()? {
        candidates = candidates.saturating_add(1);
        let structural = decode_structural_row((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
            row.get(7)?,
            row.get(8)?,
            row.get(9)?,
        ))?;
        if structural.observed_at_unix_ns >= end
            && structural_row_matches(stream, &structural, query, scope, anchors, watermark)?
                .is_some()
        {
            exists = true;
            break;
        }
    }
    drop(rows);
    work.trace_member_vm_steps = work
        .trace_member_vm_steps
        .saturating_add(record_vm_steps(&statement, work));
    work.trace_member_candidates = work.trace_member_candidates.saturating_add(candidates);
    Ok((exists, !exists && candidates > scan_budget))
}

fn decode_optional_kind(
    json: Option<String>,
    kind_code: Option<i64>,
    state_code: Option<i64>,
) -> Result<Option<KernelObservationKind>> {
    let Some(json) = json else {
        return Ok(None);
    };
    if json.len() > MAX_KIND_JSON_BYTES {
        return Err(StoreError::Invalid(
            "stored observation kind exceeds byte limit",
        ));
    }
    let Some(kind_code) = kind_code else {
        return Err(StoreError::Invalid("stored observation kind is invalid"));
    };
    Ok(Some(decode_observation_kind(kind_code, state_code, &json)?))
}

type RawTraceMemberRow = (
    String,
    i64,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<Vec<u8>>,
);

fn member_row(row: RawTraceMemberRow) -> Result<TraceMember> {
    let (
        span_json,
        span_code,
        span_state,
        summary_json,
        summary_code,
        summary_state,
        usage_json,
        usage_code,
        usage_state,
        cost_json,
        cost_code,
        cost_state,
        session_bytes,
    ) = row;
    if span_json.len() > MAX_KIND_JSON_BYTES {
        return Err(StoreError::Invalid(
            "stored observation kind exceeds byte limit",
        ));
    }
    let span_kind = decode_observation_kind(span_code, span_state, &span_json)?;
    let KernelObservationKind::TraceSpan(span) = span_kind else {
        return Err(StoreError::Invalid("unexpected retained trace span kind"));
    };
    let classification = match decode_optional_kind(summary_json, summary_code, summary_state)? {
        Some(KernelObservationKind::TraceSpanSummary(summary))
            if summary.trace_id == span.trace_id && summary.span_id == span.span_id =>
        {
            Some(Classification {
                agent_run: summary.agent_run,
                reported_error: summary.reported_error,
            })
        }
        _ => None,
    };
    let usage = match decode_optional_kind(usage_json, usage_code, usage_state)? {
        Some(KernelObservationKind::SpanTokenUsage(usage))
            if usage.span.trace_id == span.trace_id && usage.span.span_id == span.span_id =>
        {
            Some(usage)
        }
        _ => None,
    };
    let cost = match decode_optional_kind(cost_json, cost_code, cost_state)? {
        Some(KernelObservationKind::ReportedCost(cost))
            if cost
                .span
                .as_ref()
                .is_some_and(|id| id.trace_id == span.trace_id && id.span_id == span.span_id) =>
        {
            Some(cost)
        }
        _ => None,
    };
    let session = session_bytes.map(decode_stored_session).transpose()?;
    Ok(TraceMember {
        span,
        session,
        classification,
        usage,
        cost,
    })
}

fn query_trace_members(
    connection: &Connection,
    query: &UsageHistoryQuery,
    scope: &ScopeFilter,
    anchors: &ScopeAnchors,
    stream: &UsageStream,
    trace_id: &str,
    watermark: i64,
    capacity: usize,
    work: &mut UsageProjectionWork,
) -> Result<(Vec<TraceMember>, bool)> {
    let scan_budget = MAX_TRACE_LOOKUP_SCAN_ROWS.saturating_sub(work.trace_member_candidates);
    if scan_budget == 0 {
        return Ok((Vec::new(), true));
    }
    let scan_limit = i64::try_from(scan_budget.saturating_add(1))
        .map_err(|_| StoreError::Invalid("trace membership scan limit is invalid"))?;
    let sql = "WITH candidates AS MATERIALIZED (
             SELECT o.source_key, o.event_id, o.revision, o.observed_at_unix_ns,
                     o.history_sequence, o.kind_json, o.kind_code, o.state_code,
                     o.session_key, o.turn_id, o.worker_id
             FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_trace
             WHERE o.source_key = ?1 AND o.scope = 'session'
               AND o.kind_code = 26
               AND json_extract(o.kind_json, '$.trace_id') = ?2
             LIMIT ?3
          )
          SELECT o.event_id, o.revision, o.observed_at_unix_ns,
                 o.history_sequence, o.session_key, o.turn_id, o.worker_id,
                 o.kind_json, o.kind_code, o.state_code,
                 CASE WHEN summary.history_sequence <= ?4 THEN summary.kind_json END,
                 CASE WHEN summary.history_sequence <= ?4 THEN summary.kind_code END,
                 CASE WHEN summary.history_sequence <= ?4 THEN summary.state_code END,
                 CASE WHEN usage.history_sequence <= ?4 THEN usage.kind_json END,
                 CASE WHEN usage.history_sequence <= ?4 THEN usage.kind_code END,
                 CASE WHEN usage.history_sequence <= ?4 THEN usage.state_code END,
                 CASE WHEN cost.history_sequence <= ?4 THEN cost.kind_json END,
                 CASE WHEN cost.history_sequence <= ?4 THEN cost.kind_code END,
                 CASE WHEN cost.history_sequence <= ?4 THEN cost.state_code END,
                 ss.session_id
          FROM candidates AS o
          LEFT JOIN agenturm_v2_session_keys AS ss
            ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         LEFT JOIN agenturm_observations AS summary
           ON summary.source_key = o.source_key AND summary.revision = 0
          AND summary.event_id = o.event_id || ':summary'
          AND summary.observed_at_unix_ns = o.observed_at_unix_ns
          AND summary.session_key = o.session_key
          AND summary.turn_id IS o.turn_id AND summary.worker_id IS o.worker_id
         LEFT JOIN agenturm_observations AS usage
           ON usage.source_key = o.source_key AND usage.revision = 0
          AND usage.event_id = 'otlp-usage:' || substr(o.event_id, 6)
          AND usage.observed_at_unix_ns = o.observed_at_unix_ns
          AND usage.session_key = o.session_key
          AND usage.turn_id IS o.turn_id AND usage.worker_id IS o.worker_id
         LEFT JOIN agenturm_observations AS cost
           ON cost.source_key = o.source_key AND cost.revision = 0
          AND cost.event_id = 'otlp-cost:' || substr(o.event_id, 6)
           AND cost.observed_at_unix_ns = o.observed_at_unix_ns
           AND cost.session_key = o.session_key
           AND cost.turn_id IS o.turn_id AND cost.worker_id IS o.worker_id";
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map(
        params![stream.source_key, trace_id, scan_limit, watermark],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, Option<i64>>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<i64>>(11)?,
                row.get::<_, Option<i64>>(12)?,
                row.get::<_, Option<String>>(13)?,
                row.get::<_, Option<i64>>(14)?,
                row.get::<_, Option<i64>>(15)?,
                row.get::<_, Option<String>>(16)?,
                row.get::<_, Option<i64>>(17)?,
                row.get::<_, Option<i64>>(18)?,
                row.get::<_, Option<Vec<u8>>>(19)?,
            ))
        },
    )?;
    let mut candidates = 0usize;
    let mut ordered_members = Vec::with_capacity(capacity.saturating_add(1));
    for row in rows {
        let (
            event_id,
            revision,
            observed_at,
            history_sequence,
            session_key,
            turn_id,
            worker_id,
            span_json,
            span_code,
            span_state,
            summary_json,
            summary_code,
            summary_state,
            usage_json,
            usage_code,
            usage_state,
            cost_json,
            cost_code,
            cost_state,
            session_bytes,
        ) = row?;
        candidates = candidates.saturating_add(1);
        // The raw scan limit is only a work bound. Membership eligibility and
        // the deterministic V1 ordering are applied before the per-trace
        // result limit below.
        if revision != 0 || history_sequence > watermark {
            continue;
        }
        let observed_at = u64::try_from(observed_at)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        let member = member_row((
            span_json,
            span_code,
            span_state,
            summary_json,
            summary_code,
            summary_state,
            usage_json,
            usage_code,
            usage_state,
            cost_json,
            cost_code,
            cost_state,
            session_bytes,
        ))?;
        let canonical_event = format!("otlp:{}:{}", member.span.trace_id, member.span.span_id);
        if member.span.trace_id != trace_id
            || event_id != canonical_event
            || !structural_identity_matches(
                stream,
                query,
                scope,
                anchors,
                session_key,
                turn_id.as_deref(),
                worker_id.as_deref(),
                member.span.target_source_id.as_deref(),
            )
        {
            continue;
        }
        ordered_members.push((observed_at, event_id, member));
    }
    let scan_limited = candidates > scan_budget;
    work.trace_member_candidates = work.trace_member_candidates.saturating_add(candidates);
    work.trace_member_vm_steps = work
        .trace_member_vm_steps
        .saturating_add(record_vm_steps(&statement, work));
    ordered_members.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.as_bytes().cmp(right.1.as_bytes()))
    });
    let membership_limited = ordered_members.len() > capacity;
    ordered_members.truncate(capacity.saturating_add(1));
    let members = ordered_members
        .into_iter()
        .map(|(_, _, member)| member)
        .collect();
    Ok((members, scan_limited || membership_limited))
}

fn day_index(timestamp: u64, first: u64) -> Result<usize> {
    timestamp
        .checked_sub(first)
        .map(|delta| (delta / DAY_NS) as usize)
        .filter(|day| *day < USAGE_DAYS)
        .ok_or(StoreError::Invalid(
            "telemetry timestamp is outside its usage bucket",
        ))
}

/// Activity logs are only retained under OTLP sources. Discover that bounded
/// source set before probing the global time index, otherwise unrelated
/// observations from non-OTLP sources consume the log scan budget.
fn activity_log_sources_present(
    connection: &Connection,
    query: &UsageHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    scope: &ScopeFilter,
    work: &mut UsageProjectionWork,
) -> Result<(bool, bool)> {
    let cross_source_scope = query.session_id.is_some()
        && scope.native_source_key.is_some()
        && scope.native_session_key.is_some();
    let exact_source = match query.source_id.as_ref() {
        Some(source) if !source.as_str().starts_with("otlp.") && !cross_source_scope => {
            return Ok((false, false));
        }
        Some(source) if source.as_str().starts_with("otlp.") && !cross_source_scope => Some(source),
        _ => None,
    };

    if let Some(source) = exact_source {
        work.source_rows_read = work.source_rows_read.saturating_add(1);
        let Some((_, bytes)) = lookup_source_record(connection, source.as_str())? else {
            return Ok((false, false));
        };
        let stored_source = decode_stored_source(bytes)?;
        if stored_source != source.as_str() {
            return Err(StoreError::Invalid("stored source ID is invalid"));
        }
        return Ok((true, false));
    }

    let discovery_query = UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id: query.snapshot_id,
        end_unix_ns: query.end_unix_ns,
    };
    let (streams, source_scan_limited) =
        enumerate_streams(connection, &discovery_query, allowed_sources, work)?;
    let found = streams
        .iter()
        .any(|stream| stream.source_id.starts_with("otlp."));
    Ok((found, source_scan_limited))
}

fn query_trace_window(
    connection: &Connection,
    query: &UsageHistoryQuery,
    first: u64,
    cutoff: u64,
    watermark: i64,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    native: &[NativeEvidence; USAGE_DAYS],
    totals: &mut DailyTelemetry,
    work: &mut UsageProjectionWork,
) -> Result<ScopeAnchors> {
    let scope = ScopeFilter::new(connection, query)?;
    let (candidates, cutoff_time, scan_limited, anchors) = query_structural_candidates(
        connection,
        query,
        first,
        cutoff,
        query.end_unix_ns,
        watermark,
        allowed_sources,
        work,
    )?;
    let mut groups: BTreeMap<(String, String), CohortKey> = BTreeMap::new();
    for candidate in &candidates {
        let key = (candidate.source_id.clone(), candidate.trace_id.clone());
        let entry = groups.entry(key).or_insert_with(|| CohortKey {
            source_key: candidate.source_key,
            source_id: candidate.source_id.clone(),
            trace_id: candidate.trace_id.clone(),
            last: candidate.observed_at_unix_ns,
        });
        entry.last = entry.last.max(candidate.observed_at_unix_ns);
    }
    let mut cohort: Vec<CohortKey> = groups.into_values().collect();
    cohort.sort_by(|left, right| {
        right
            .last
            .cmp(&left.last)
            .then_with(|| left.source_id.as_bytes().cmp(right.source_id.as_bytes()))
            .then_with(|| left.trace_id.as_bytes().cmp(right.trace_id.as_bytes()))
    });
    cohort.truncate(MAX_TRACES + 1);
    let mut remaining = MAX_MEMBERS;
    if scan_limited && cutoff_time.is_none() {
        totals.partial_before_day = Some(USAGE_DAYS - 1);
    }
    for (index, group) in cohort.into_iter().enumerate() {
        let day = day_index(group.last, first)?;
        if index == 0
            && let Some(cutoff) = cutoff_time
        {
            totals.partial_before_day = Some(day_index(cutoff, first)?);
        }
        if index == MAX_TRACES {
            totals.partial_before_day = Some(
                totals
                    .partial_before_day
                    .map_or(day, |other| other.max(day)),
            );
            break;
        }
        let session_key = match query.session_id.as_deref() {
            Some(session_id) => lookup_session_key(connection, group.source_key, session_id)?,
            None => None,
        };
        let stream = UsageStream {
            source_key: group.source_key,
            source_id: group.source_id.clone(),
            session_key,
        };
        let (has_later_span, lookup_limited) = trace_exists_later(
            connection,
            query,
            &scope,
            &anchors,
            &stream,
            &group.trace_id,
            query.end_unix_ns,
            watermark,
            work,
        )?;
        if lookup_limited {
            totals.partial_before_day = Some(
                totals
                    .partial_before_day
                    .map_or(USAGE_DAYS - 1, |day| day.max(USAGE_DAYS - 1)),
            );
            continue;
        }
        if has_later_span {
            continue;
        }
        let capacity = remaining.min(MAX_PER_TRACE);
        let (group_members, complete) = if capacity == 0 {
            (Vec::new(), false)
        } else {
            let (rows, candidate_limited) = query_trace_members(
                connection,
                query,
                &scope,
                &anchors,
                &stream,
                &group.trace_id,
                watermark,
                capacity,
                work,
            )?;
            let complete = rows.len() <= capacity && !candidate_limited;
            let mut members = rows;
            members.truncate(capacity);
            (members, complete)
        };
        remaining -= group_members.len();
        totals.membership_limited |= !complete;
        summarize_trace(
            &group_members,
            complete,
            &mut totals.traces[day],
            &mut totals.combined[day],
            &native[day],
        );
    }
    Ok(anchors)
}

fn query_log_window(
    connection: &Connection,
    query: &UsageHistoryQuery,
    first: u64,
    cutoff: u64,
    watermark: i64,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    shared_anchors: &ScopeAnchors,
    native: &[NativeEvidence; USAGE_DAYS],
    totals: &mut DailyTelemetry,
    work: &mut UsageProjectionWork,
) -> Result<()> {
    let scope = ScopeFilter::new(connection, query)?;
    let (has_activity_log_sources, source_scan_limited) =
        activity_log_sources_present(connection, query, allowed_sources, &scope, work)?;
    if source_scan_limited {
        totals.partial_before_day = Some(USAGE_DAYS - 1);
    }
    if !has_activity_log_sources && !source_scan_limited {
        return Ok(());
    }
    let needs_anchor_scope = query.session_id.is_some()
        && scope.native_source_key.is_some()
        && scope.native_session_key.is_some();
    let fallback_anchors = if needs_anchor_scope && !shared_anchors.loaded {
        let (anchors, _) = query_scope_anchors(
            connection,
            &scope,
            watermark,
            MAX_LOG_ANCHOR_SCAN_ROWS,
            work,
        )?;
        Some(anchors)
    } else {
        None
    };
    // Cross-source logs are admitted only by this bounded native-anchor set;
    // when it is incomplete, unmatched candidates mark their day partial below.
    let anchors = fallback_anchors.as_ref().unwrap_or(shared_anchors);
    let scan_limit = i64::try_from(MAX_LOG_SCAN_ROWS + 1)
        .map_err(|_| StoreError::Invalid("activity log scan limit is invalid"))?;
    let lower = first.max(cutoff);
    let mut scan = connection.prepare(
        "WITH candidates AS MATERIALIZED (
             SELECT o.source_key, o.event_id, o.revision, o.observed_at_unix_ns
             FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_time
             WHERE o.observed_at_unix_ns >= ?1 AND o.observed_at_unix_ns < ?2
             ORDER BY o.observed_at_unix_ns DESC, o.source_key DESC,
                      o.event_id DESC, o.revision DESC
             LIMIT ?3
         )
         SELECT count(*), min(observed_at_unix_ns) FROM candidates",
    )?;
    let (scan_rows, oldest_scan_row): (i64, Option<i64>) = scan.query_row(
        params![lower as i64, query.end_unix_ns as i64, scan_limit],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    work.activity_log_vm_steps = work
        .activity_log_vm_steps
        .saturating_add(record_vm_steps(&scan, work));
    work.activity_log_candidates = work
        .activity_log_candidates
        .saturating_add(scan_rows.max(0) as usize);
    if scan_rows > MAX_LOG_SCAN_ROWS as i64 {
        let oldest = oldest_scan_row
            .and_then(|value| u64::try_from(value).ok())
            .ok_or(StoreError::Invalid(
                "stored activity scan timestamp is invalid",
            ))?;
        let day = day_index(oldest, first)?;
        totals.partial_before_day = Some(
            totals
                .partial_before_day
                .map_or(day, |earlier| earlier.max(day)),
        );
    }
    let mut clauses = Vec::<String>::new();
    let mut bindings = Vec::<Value>::new();
    let bind = |bindings: &mut Vec<Value>, value: Value| -> String {
        bindings.push(value);
        format!("?{}", bindings.len())
    };
    clauses.push(
        "o.scope = 'session' AND o.kind_code = 15 AND o.revision = 0
         AND substr(CAST(s.source_id AS TEXT), 1, 5) = 'otlp.'
         AND json_extract(o.kind_json, '$.kind') = 'otlp_activity_log'"
            .into(),
    );
    let watermark_ph = bind(&mut bindings, Value::Integer(watermark));
    clauses.push(format!("o.history_sequence <= {watermark_ph}"));
    let lower_ph = bind(&mut bindings, Value::Integer(lower as i64));
    let end_ph = bind(&mut bindings, Value::Integer(query.end_unix_ns as i64));
    clauses.push(format!(
        "o.observed_at_unix_ns >= {lower_ph} AND o.observed_at_unix_ns < {end_ph}"
    ));
    if let Some(session_id) = query.session_id.as_deref() {
        clauses.push(format!(
            "ss.session_id = {}",
            bind(&mut bindings, Value::Blob(session_id.as_bytes().to_vec()))
        ));
    }
    if let Some(allowed) = allowed_sources {
        if allowed.is_empty() {
            clauses.push("0".into());
        } else {
            let bounded: Vec<_> = allowed.iter().take(MAX_USAGE_SOURCES).cloned().collect();
            if allowed.len() > bounded.len() {
                totals.partial_before_day = Some(USAGE_DAYS - 1);
            }
            let allowed_json = bind(&mut bindings, Value::Text(serde_json::to_string(&bounded)?));
            clauses.push(format!(
                "s.source_id IN (SELECT CAST(value AS BLOB) FROM json_each({allowed_json}))"
            ));
        }
    }
    if let Some(filter_source) = scope.source_filter.as_deref() {
        match query.session_id.as_deref() {
            Some(_) if scope.native_source_key.is_some() && scope.native_session_key.is_some() => {
                bindings.push(Value::Blob(filter_source.as_bytes().to_vec()));
                let own_source_ph = bindings.len();
                bindings.push(Value::Text(filter_source.to_owned()));
                let target_ph = bindings.len();
                clauses.push(format!(
                    "(s.source_id = ?{own_source_ph}
                      OR json_extract(o.kind_json, '$.target_source_id') = ?{target_ph})"
                ));
            }
            _ => clauses.push(format!(
                "s.source_id = {}",
                bind(
                    &mut bindings,
                    Value::Blob(filter_source.as_bytes().to_vec())
                )
            )),
        }
    }
    clauses.push(format!(
        "NOT EXISTS (
            SELECT 1 FROM agenturm_observations AS t
            WHERE t.scope = 'session' AND t.source_key = o.source_key
              AND t.session_key = o.session_key AND t.kind_code = 26
              AND t.revision = 0 AND t.history_sequence <= {watermark_ph}
              AND t.event_id = 'otlp:' || json_extract(t.kind_json, '$.trace_id')
                  || ':' || json_extract(t.kind_json, '$.span_id')
              AND json_extract(t.kind_json, '$.target_source_id')
                  IS json_extract(o.kind_json, '$.target_source_id'))"
    ));
    let scan_limit_ph = bind(&mut bindings, Value::Integer(MAX_LOG_SCAN_ROWS as i64));
    let sql = format!(
        "WITH candidates AS MATERIALIZED (
             SELECT o.source_key, o.event_id, o.revision, o.observed_at_unix_ns
             FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_time
             WHERE o.observed_at_unix_ns >= {lower_ph}
               AND o.observed_at_unix_ns < {end_ph}
             ORDER BY o.observed_at_unix_ns DESC, o.source_key DESC,
                      o.event_id DESC, o.revision DESC
             LIMIT {scan_limit_ph}
         )
          SELECT o.observed_at_unix_ns, ss.session_id, o.source_key, o.turn_id, o.worker_id,
                 CAST(s.source_id AS TEXT), o.event_id, o.revision,
                 json_extract(o.kind_json, '$.target_source_id')
          FROM candidates AS c
          JOIN agenturm_observations AS o
            ON o.source_key = c.source_key AND o.event_id = c.event_id
               AND o.revision = c.revision
          JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
          LEFT JOIN agenturm_v2_session_keys AS ss
            ON ss.session_key = o.session_key AND ss.source_key = o.source_key
          WHERE {}",
        clauses.join(" AND ")
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(bindings.iter().cloned()))?;
    let mut log_candidates = Vec::new();
    let mut log_rows_examined = 0usize;
    while let Some(row) = rows.next()? {
        log_rows_examined = log_rows_examined.saturating_add(1);
        let observed_at: i64 = row.get(0)?;
        let observed_at = u64::try_from(observed_at)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        let source_key: i64 = row.get(2)?;
        let turn_id: Option<String> = row.get(3)?;
        let worker_id: Option<String> = row.get(4)?;
        let source_id: String = row.get(5)?;
        let event_id: String = row.get(6)?;
        let revision: i64 = row.get(7)?;
        let target_source_id: Option<String> = row.get(8)?;
        let scope_matches = match scope.source_filter.as_deref() {
            None => true,
            Some(_) if scope.native_source_key == Some(source_key) => true,
            Some(source_id)
                if target_source_id.as_deref() == Some(source_id)
                    && query.session_id.is_some()
                    && scope.native_source_key.is_some()
                    && scope.native_session_key.is_some() =>
            {
                anchors.matches(turn_id.as_deref(), worker_id.as_deref())
            }
            Some(_) => false,
        };
        if !scope_matches {
            let unresolved_cross_source = scope
                .source_filter
                .as_deref()
                .zip(target_source_id.as_deref())
                .is_some_and(|(source_id, target)| {
                    target == source_id
                        && scope.native_source_key.is_some_and(|key| key != source_key)
                        && query.session_id.is_some()
                        && anchors.scan_limited
                });
            if unresolved_cross_source {
                let day = day_index(observed_at, first)?;
                totals.partial_before_day = Some(
                    totals
                        .partial_before_day
                        .map_or(day, |earlier| earlier.max(day)),
                );
            }
            continue;
        }
        let session_bytes: Option<Vec<u8>> = row.get(1)?;
        let session = session_bytes.map(decode_stored_session).transpose()?;
        log_candidates.push((
            observed_at,
            source_id,
            event_id,
            source_key,
            revision,
            session,
        ));
    }
    drop(rows);
    work.activity_log_vm_steps = work
        .activity_log_vm_steps
        .saturating_add(record_vm_steps(&statement, work));
    work.activity_log_rows_examined = work
        .activity_log_rows_examined
        .saturating_add(log_rows_examined);
    log_candidates.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.as_bytes().cmp(right.1.as_bytes()))
            .then_with(|| left.2.as_bytes().cmp(right.2.as_bytes()))
    });
    let mut payload_statement = connection.prepare(
        "SELECT length(CAST(kind_json AS BLOB)), kind_json, kind_code, state_code
         FROM agenturm_observations
         WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
    )?;
    for (index, (observed_at, _source_id, _event_id, source_key, revision, session)) in
        log_candidates.into_iter().enumerate()
    {
        let day = day_index(observed_at, first)?;
        if index == MAX_LOGS {
            totals.partial_before_day = Some(
                totals
                    .partial_before_day
                    .map_or(day, |earlier| earlier.max(day)),
            );
            break;
        }
        let payload = payload_statement
            .query_row(params![source_key, _event_id, revision], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?
            .ok_or(StoreError::Invalid("retained activity log disappeared"))?;
        let (length, json, kind_code, state_code): (i64, String, i64, Option<i64>) = payload;
        work.activity_log_vm_steps = work
            .activity_log_vm_steps
            .saturating_add(record_vm_steps(&payload_statement, work));
        let length = usize::try_from(length)
            .map_err(|_| StoreError::Invalid("stored observation kind length is invalid"))?;
        if length > MAX_KIND_JSON_BYTES {
            return Err(StoreError::Invalid(
                "stored observation kind exceeds byte limit",
            ));
        }
        if json.len() != length {
            return Err(StoreError::Invalid(
                "stored observation kind length is invalid",
            ));
        }
        let kind = decode_observation_kind(kind_code, state_code, &json)?;
        let KernelObservationKind::OtlpActivityLog(log) = kind else {
            return Err(StoreError::Invalid("unexpected retained activity log kind"));
        };
        let bucket = &mut totals.logs[day];
        bucket.count += 1;
        bucket.errors += usize::from(log.reported_error);
        let combined = &mut totals.combined[day];
        let identity = log
            .target_source_id
            .as_deref()
            .zip(session.as_deref())
            .filter(|_| log.usage.is_some());
        if let Some((target, session)) = identity {
            combined
                .claims
                .insert((target.to_owned(), session.to_owned()));
        }
        let overlaps = identity.is_some_and(|(target, session)| {
            native[day]
                .rows
                .contains_key(&(target.to_owned(), session.to_owned()))
        });
        if let Some(usage) = log.usage {
            let values = [
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_input_tokens,
                usage.cache_write_input_tokens,
                usage.reasoning_output_tokens,
                usage.total_tokens,
            ];
            bucket.tokens.add(values);
            if values.iter().any(Option::is_some) {
                if overlaps {
                    combined.excluded += 1;
                } else {
                    combined.tokens.add(values);
                }
            }
        }
        if let Some(cost) = log.cost {
            bucket.costs.add(&cost.currency, cost.nanounits);
            combined.costs.add(&cost.currency, cost.nanounits);
        }
    }
    Ok(())
}

fn query_daily_telemetry(
    connection: &Connection,
    query: &UsageHistoryQuery,
    first: u64,
    cutoff: u64,
    watermark: i64,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    native: &[NativeEvidence; USAGE_DAYS],
    work: &mut UsageProjectionWork,
) -> Result<DailyTelemetry> {
    let mut totals = DailyTelemetry {
        traces: std::array::from_fn(|_| DayTraceReports::default()),
        logs: std::array::from_fn(|_| DayLogReports::default()),
        combined: std::array::from_fn(|_| DayCombined::default()),
        partial_before_day: None,
        membership_limited: false,
    };
    let anchors = query_trace_window(
        connection,
        query,
        first,
        cutoff,
        watermark,
        allowed_sources,
        native,
        &mut totals,
        work,
    )?;
    query_log_window(
        connection,
        query,
        first,
        cutoff,
        watermark,
        allowed_sources,
        &anchors,
        native,
        &mut totals,
        work,
    )?;
    Ok(totals)
}

pub(super) fn query_usage_history(
    connection: &Connection,
    query: &UsageHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<UsageHistoryPage> {
    let mut work = UsageProjectionWork::default();
    query_usage_history_with_work(connection, query, allowed_sources, &mut work)
}

pub(super) fn query_usage_history_with_work(
    connection: &Connection,
    query: &UsageHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    work: &mut UsageProjectionWork,
) -> Result<UsageHistoryPage> {
    query_usage_history_with_limits(
        connection,
        query,
        allowed_sources,
        MAX_USAGE_ROWS,
        MAX_USAGE_SCAN_ROWS,
        USAGE_CANDIDATE_PAGE_ROWS,
        work,
    )
}

/// Test-only C10 probe that consumes the compact usage index in fixed-size
/// keyset pages until exhaustion or the explicit candidate/report budgets.
#[cfg(test)]
pub(super) fn query_usage_history_diagnostic_for_test(
    connection: &Connection,
    query: &UsageHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    report_limit: usize,
    scan_budget: usize,
    page_rows: usize,
) -> Result<(UsageHistoryPage, UsageProjectionWork)> {
    assert!(report_limit > 0, "diagnostic report limit must be nonzero");
    assert!(scan_budget > 0, "diagnostic scan budget must be nonzero");
    assert!(page_rows > 0, "diagnostic page size must be nonzero");
    let mut work = UsageProjectionWork::default();
    let page = query_usage_history_with_limits(
        connection,
        query,
        allowed_sources,
        report_limit,
        scan_budget,
        page_rows,
        &mut work,
    )?;
    Ok((page, work))
}

fn query_usage_history_with_limits(
    connection: &Connection,
    query: &UsageHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    report_limit: usize,
    scan_budget: usize,
    page_rows: usize,
    work: &mut UsageProjectionWork,
) -> Result<UsageHistoryPage> {
    if let Some(session) = &query.session_id {
        if query.source_id.is_none() {
            return Err(StoreError::Invalid(
                "usage session requires an exact source",
            ));
        }
        validate_identifier(session, MAX_SESSION_KEY_BYTES, "usage session ID")?;
    }
    if query
        .source_id
        .as_ref()
        .is_some_and(|source| allowed_sources.is_some_and(|allowed| !allowed.contains(source)))
    {
        return Err(StoreError::Invalid("usage source is unavailable"));
    }
    let end = query.end_unix_ns;
    if !(DAY_NS * (USAGE_DAYS as u64 - 1)..=i64::MAX as u64).contains(&end) {
        return Err(StoreError::Invalid("usage window end is invalid"));
    }
    let first = (end / DAY_NS - (USAGE_DAYS as u64 - 1)) * DAY_NS;
    with_read_fence(connection, |connection| {
        let (snapshot_id, watermark) = resolve_snapshot(connection, query.snapshot_id)?;
        let cutoff = read_retention_cutoff(connection)?;
        let (mut counters, truncated_day) = query_raw_usage(
            connection,
            query,
            first,
            cutoff,
            watermark,
            allowed_sources,
            report_limit,
            scan_budget,
            page_rows,
            work,
        )?;
        let mut native: [NativeEvidence; USAGE_DAYS] =
            std::array::from_fn(|day| std::mem::take(&mut counters[day].native_rows));
        let mut telemetry = query_daily_telemetry(
            connection,
            query,
            first,
            cutoff,
            watermark,
            allowed_sources,
            &native,
            work,
        )?;
        let partial_before_day = match (truncated_day, telemetry.partial_before_day) {
            (Some(left), Some(right)) => Some(left.max(right)),
            (left, right) => left.or(right),
        };
        let mut combined_days: [CombinedUsageTotals; USAGE_DAYS] =
            std::array::from_fn(|_| CombinedUsageTotals::default());
        for day in 0..USAGE_DAYS {
            combined_days[day] = build_combined(
                std::mem::take(&mut native[day].rows),
                std::mem::take(&mut telemetry.combined[day]),
            );
        }
        let membership_limited = telemetry.membership_limited;
        let mut days = counters.into_iter().enumerate();
        let mut trace_days = telemetry.traces.into_iter();
        let mut log_days = telemetry.logs.into_iter();
        Ok(UsageHistoryPage {
            snapshot_id,
            end_unix_ns: end,
            retention_cutoff_unix_ns: cutoff,
            scan_limited: partial_before_day.is_some() || membership_limited,
            days: std::array::from_fn(|_| {
                let (index, counters) = days.next().expect("seven usage buckets");
                let start_unix_ns = first + index as u64 * DAY_NS;
                let trace_day = trace_days.next().expect("seven trace buckets");
                let log_day = log_days.next().expect("seven log buckets");
                UsageDay {
                    start_unix_ns,
                    native: counters.native.totals(),
                    span: counters.span.totals(),
                    traces: trace_day.totals(),
                    logs: log_day.totals(),
                    combined: combined_days[index].clone(),
                    retention_partial: cutoff > start_unix_ns,
                    scan_partial: partial_before_day.is_some_and(|limit| index <= limit),
                }
            }),
        })
    })
}
