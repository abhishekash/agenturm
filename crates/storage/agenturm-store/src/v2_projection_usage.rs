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
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

const DAY_NS: u64 = 86_400_000_000_000;
const MAX_USAGE_ROWS: usize = 16_384;
const MAX_TRACES: usize = 2_048;
const MAX_MEMBERS: usize = 16_384;
const MAX_PER_TRACE: usize = 1_024;
const MAX_LOGS: usize = 8_192;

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
) -> Result<Vec<UsageStream>> {
    let mut work = ProjectionReadWork::default();
    let mut records = Vec::<(i64, String)>::new();
    if let Some(allowed) = allowed_sources {
        for source in allowed {
            let Some((source_key, bytes)) = lookup_source_record(connection, source.as_str())?
            else {
                continue;
            };
            let source_id = decode_stored_source(bytes)?;
            if source_id != source.as_str() {
                return Err(StoreError::Invalid("stored source ID is invalid"));
            }
            records.push((source_key, source_id));
        }
    } else {
        let mut boundary: Option<Vec<u8>> = None;
        loop {
            let rows = read_source_dictionary_page(connection, boundary.as_deref(), &mut work)?;
            if rows.is_empty() {
                break;
            }
            let count = rows.len();
            let last_boundary = rows.last().map(|(_, bytes)| bytes.clone());
            for (source_key, bytes) in rows {
                records.push((source_key, decode_stored_source(bytes)?));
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
    Ok(streams)
}

fn v2_indexes_page() -> usize {
    crate::v2_indexes::SOURCE_METADATA_PAGE_ROWS
}

struct ScopeFilter {
    source_filter: Option<String>,
    native_source_key: Option<i64>,
    native_session_key: Option<i64>,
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

fn query_raw_usage(
    connection: &Connection,
    query: &UsageHistoryQuery,
    first: u64,
    cutoff: u64,
    watermark: i64,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<([DayCounters; USAGE_DAYS], Option<usize>)> {
    let scope = ScopeFilter::new(connection, query)?;
    let mut clauses = vec![
        "o.history_sequence <= ?1".to_owned(),
        "o.kind_code IN (23, 28)".to_owned(),
        "o.observed_at_unix_ns >= ?2 AND o.observed_at_unix_ns < ?3".to_owned(),
        "NOT EXISTS (
            SELECT 1 FROM agenturm_observations AS newer
            WHERE newer.source_key = o.source_key AND newer.event_id = o.event_id
              AND newer.revision > o.revision AND newer.history_sequence <= ?1
            UNION ALL
            SELECT 1 FROM agenturm_retired_observations AS retired
            WHERE retired.source_id = CAST(s.source_id AS TEXT)
              AND retired.event_id = o.event_id AND retired.revision > o.revision
        )"
        .to_owned(),
    ];
    let mut bindings = vec![
        Value::Integer(watermark),
        Value::Integer(first.max(cutoff) as i64),
        Value::Integer(query.end_unix_ns as i64),
    ];
    let mut bind = |value: Value| {
        bindings.push(value);
        format!("?{}", bindings.len())
    };
    if let Some(session_id) = query.session_id.as_deref() {
        let session = bind(Value::Blob(session_id.as_bytes().to_vec()));
        clauses.push(format!("ss.session_id = {session}"));
    }
    if let Some(allowed) = allowed_sources {
        if allowed.is_empty() {
            clauses.push("0".into());
        } else {
            let allowed = bind(Value::Text(serde_json::to_string(allowed)?));
            clauses.push(format!(
                "s.source_id IN (SELECT CAST(value AS BLOB) FROM json_each({allowed}))"
            ));
        }
    }
    if let Some(source) = query.source_id.as_ref() {
        let source_key = scope.native_source_key.zip(scope.native_session_key);
        let own_source = bind(Value::Blob(source.as_str().as_bytes().to_vec()));
        if let (Some((native_source_key, native_session_key)), Some(session_id)) =
            (source_key, query.session_id.as_deref())
        {
            let attributed_source = bind(Value::Text(source.as_str().to_owned()));
            let anchor_source = bind(Value::Integer(native_source_key));
            let anchor_session = bind(Value::Integer(native_session_key));
            let session_id = bind(Value::Blob(session_id.as_bytes().to_vec()));
            clauses.push(format!(
                "(s.source_id = {own_source}
                  OR (o.kind_code = 23
                      AND json_extract(o.kind_json, '$.target_source_id') = {attributed_source}
                      AND ss.session_id = {session_id}
                      AND EXISTS (
                          SELECT 1 FROM agenturm_observations AS anchor
                          WHERE anchor.source_key = {anchor_source}
                            AND anchor.session_key = {anchor_session}
                            AND anchor.scope = 'session'
                            AND anchor.history_sequence <= ?1
                            AND anchor.kind_code <> 26
                            AND (o.turn_id IS NULL OR (anchor.turn_id = o.turn_id
                                 AND anchor.worker_id IS o.worker_id)))))"
            ));
        } else {
            clauses.push(format!("s.source_id = {own_source}"));
        }
    }
    let sql = format!(
        "SELECT o.observed_at_unix_ns, s.source_id, ss.session_id,
                length(CAST(o.kind_json AS BLOB)), o.kind_json, o.kind_code, o.state_code
         FROM agenturm_observations AS o
         JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE {}
         ORDER BY o.observed_at_unix_ns DESC, s.source_id DESC,
                  o.event_id DESC, o.revision DESC
         LIMIT {}",
        clauses.join(" AND "),
        MAX_USAGE_ROWS + 1
    );
    drop(bind);
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(bindings.iter().cloned()))?;
    let mut counters: [DayCounters; USAGE_DAYS] = std::array::from_fn(|_| DayCounters::default());
    let mut truncated_day = None;
    for index in 0..=MAX_USAGE_ROWS {
        let Some(row) = rows.next()? else {
            break;
        };
        let observed_at = u64::try_from(row.get::<_, i64>(0)?)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        let day = day_index(observed_at, first)?;
        if index == MAX_USAGE_ROWS {
            truncated_day = Some(day);
            break;
        }
        let source = decode_stored_source(row.get::<_, Vec<u8>>(1)?)?;
        let session = row
            .get::<_, Option<Vec<u8>>>(2)?
            .map(decode_stored_session)
            .transpose()?;
        let length = usize::try_from(row.get::<_, i64>(3)?)
            .map_err(|_| StoreError::Invalid("stored observation kind length is invalid"))?;
        if length > MAX_KIND_JSON_BYTES {
            return Err(StoreError::Invalid(
                "stored observation kind exceeds byte limit",
            ));
        }
        let json = row.get::<_, String>(4)?;
        if json.len() != length {
            return Err(StoreError::Invalid(
                "stored observation kind length is invalid",
            ));
        }
        let kind = decode_observation_kind(row.get(5)?, row.get(6)?, &json)?;
        let bucket = counters.get_mut(day).ok_or(StoreError::Invalid(
            "usage observation time is outside its bucket",
        ))?;
        add_report(bucket, &source, session.as_deref(), kind);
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

fn structural_scope_clause(
    stream: &UsageStream,
    query: &UsageHistoryQuery,
    scope: &ScopeFilter,
    bindings: &mut Vec<Value>,
    watermark_ph: &str,
) -> String {
    let mut clauses = Vec::new();
    if query.session_id.is_some() {
        match stream.session_key {
            Some(session_key) => {
                bindings.push(Value::Integer(session_key));
                clauses.push(format!("o.session_key = ?{}", bindings.len()));
            }
            None => clauses.push("0".into()),
        }
    }
    if let Some(filter_source) = scope.source_filter.as_deref()
        && stream.source_id != filter_source
    {
        let (Some(_), Some(native_source_key), Some(native_session_key)) = (
            stream.session_key,
            scope.native_source_key,
            scope.native_session_key,
        ) else {
            clauses.push("0".into());
            return clauses.join(" AND ");
        };
        bindings.push(Value::Text(filter_source.to_owned()));
        let target_ph = bindings.len();
        bindings.push(Value::Integer(native_source_key));
        let anchor_source_ph = bindings.len();
        bindings.push(Value::Integer(native_session_key));
        let anchor_session_ph = bindings.len();
        clauses.push(format!(
            "json_extract(o.kind_json, '$.target_source_id') = ?{target_ph}
             AND EXISTS (SELECT 1 FROM agenturm_observations AS anchor
                WHERE anchor.source_key = ?{anchor_source_ph}
                  AND anchor.session_key = ?{anchor_session_ph}
                  AND anchor.scope = 'session'
                  AND anchor.history_sequence <= {watermark_ph}
                  AND anchor.kind_code <> 26
                  AND (o.turn_id IS NULL OR (anchor.turn_id = o.turn_id
                       AND anchor.worker_id IS o.worker_id)))"
        ));
    }
    clauses.join(" AND ")
}

fn structural_stream_query(
    stream: &UsageStream,
    first: u64,
    cutoff: u64,
    end: u64,
    watermark: i64,
    query: &UsageHistoryQuery,
    scope: &ScopeFilter,
    cursor: Option<(i64, &str, i64)>,
) -> (String, Vec<Value>) {
    let mut clauses = Vec::new();
    let mut bindings = Vec::<Value>::new();
    let bind = |bindings: &mut Vec<Value>, value: Value| -> String {
        bindings.push(value);
        format!("?{}", bindings.len())
    };
    clauses.push(format!(
        "o.source_key = {}",
        bind(&mut bindings, Value::Integer(stream.source_key))
    ));
    let watermark_ph = bind(&mut bindings, Value::Integer(watermark));
    clauses.push(format!("o.history_sequence <= {watermark_ph}"));
    let lower = first.max(cutoff);
    clauses.push(format!(
        "o.observed_at_unix_ns >= {} AND o.observed_at_unix_ns < {}",
        bind(&mut bindings, Value::Integer(lower as i64)),
        bind(&mut bindings, Value::Integer(end as i64))
    ));
    clauses.push(
        "o.scope = 'session' AND o.kind_code = 26 AND o.revision = 0
         AND json_extract(o.kind_json, '$.kind') = 'trace_span'
         AND o.event_id = 'otlp:' || json_extract(o.kind_json, '$.trace_id')
             || ':' || json_extract(o.kind_json, '$.span_id')"
            .into(),
    );
    let scope_clause = structural_scope_clause(stream, query, scope, &mut bindings, &watermark_ph);
    if !scope_clause.is_empty() {
        clauses.push(format!("({scope_clause})"));
    }
    if let Some((observed_at, event_id, revision)) = cursor {
        let t = bind(&mut bindings, Value::Integer(observed_at));
        let e = bind(&mut bindings, Value::Text(event_id.to_owned()));
        let r = bind(&mut bindings, Value::Integer(revision));
        clauses.push(format!(
            "(o.observed_at_unix_ns, o.event_id, o.revision) < ({t}, {e}, {r})"
        ));
    }
    let sql = format!(
        "SELECT o.event_id, o.revision, o.observed_at_unix_ns,
                json_extract(o.kind_json, '$.trace_id')
         FROM agenturm_observations AS o
         WHERE {}
         ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
         LIMIT 1",
        clauses.join(" AND ")
    );
    (sql, bindings)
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

fn next_structural_row(
    connection: &Connection,
    stream: &UsageStream,
    first: u64,
    cutoff: u64,
    end: u64,
    watermark: i64,
    query: &UsageHistoryQuery,
    scope: &ScopeFilter,
    cursor: Option<(i64, &str, i64)>,
) -> Result<Option<(String, u32, u64, String)>> {
    let (sql, bindings) =
        structural_stream_query(stream, first, cutoff, end, watermark, query, scope, cursor);
    let mut statement = connection.prepare_cached(&sql)?;
    let row: Option<(String, i64, i64, Option<String>)> = statement
        .query_row(params_from_iter(bindings.iter().cloned()), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()?;
    let Some((event_id, revision, observed_at, trace_id)) = row else {
        return Ok(None);
    };
    let Some(trace_id) = trace_id else {
        return Ok(None);
    };
    let revision =
        u32::try_from(revision).map_err(|_| StoreError::Invalid("stored revision is invalid"))?;
    let observed_at_unix_ns = u64::try_from(observed_at)
        .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
    Ok(Some((event_id, revision, observed_at_unix_ns, trace_id)))
}

fn query_structural_candidates(
    connection: &Connection,
    query: &UsageHistoryQuery,
    first: u64,
    cutoff: u64,
    end: u64,
    watermark: i64,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<(Vec<TraceCandidate>, Option<u64>)> {
    let scope = ScopeFilter::new(connection, query)?;
    let streams: Vec<UsageStream> = enumerate_streams(connection, query, allowed_sources)?
        .into_iter()
        .filter(|stream| stream.source_id.starts_with("otlp."))
        .collect();
    let mut heap = BinaryHeap::<TraceCandidate>::new();
    let mut active: Vec<UsageStream> = Vec::new();
    for stream in streams {
        if let Some((event_id, revision, observed_at_unix_ns, trace_id)) = next_structural_row(
            connection, &stream, first, cutoff, end, watermark, query, &scope, None,
        )? {
            let stream_index = active.len();
            active.push(stream.clone());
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
    while rows.len() < limit {
        let Some(item) = heap.pop() else {
            break;
        };
        let cursor = (
            i64::try_from(item.observed_at_unix_ns)
                .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?,
            item.event_id.as_str(),
            i64::from(item.revision),
        );
        let next = next_structural_row(
            connection,
            &active[item.stream_index],
            first,
            cutoff,
            end,
            watermark,
            query,
            &scope,
            Some(cursor),
        )?;
        let stream_index = item.stream_index;
        let source_key = item.source_key;
        let source_id = item.source_id.clone();
        rows.push(item);
        if let Some((event_id, revision, observed_at_unix_ns, trace_id)) = next {
            heap.push(TraceCandidate {
                source_key,
                source_id,
                event_id,
                revision,
                observed_at_unix_ns,
                trace_id,
                stream_index,
            });
        }
    }
    let candidates_limited = rows.len() >= limit;
    let cutoff_time = candidates_limited
        .then(|| rows.iter().map(|row| row.observed_at_unix_ns).min())
        .flatten();
    Ok((rows, cutoff_time))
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
    stream: &UsageStream,
    trace_id: &str,
    end: u64,
    watermark: i64,
) -> Result<bool> {
    let mut clauses = Vec::new();
    let mut bindings = Vec::<Value>::new();
    let bind = |bindings: &mut Vec<Value>, value: Value| -> String {
        bindings.push(value);
        format!("?{}", bindings.len())
    };
    clauses.push(format!(
        "o.source_key = {}",
        bind(&mut bindings, Value::Integer(stream.source_key))
    ));
    let watermark_ph = bind(&mut bindings, Value::Integer(watermark));
    clauses.push(format!("o.history_sequence <= {watermark_ph}"));
    clauses.push(
        "o.scope = 'session' AND o.kind_code = 26 AND o.revision = 0
         AND json_extract(o.kind_json, '$.kind') = 'trace_span'
         AND json_extract(o.kind_json, '$.trace_id') = ?
         AND o.event_id = 'otlp:' || json_extract(o.kind_json, '$.trace_id')
             || ':' || json_extract(o.kind_json, '$.span_id')"
            .into(),
    );
    bindings.push(Value::Text(trace_id.to_owned()));
    clauses.push(format!(
        "o.observed_at_unix_ns >= {}",
        bind(&mut bindings, Value::Integer(end as i64))
    ));
    let scope_clause = structural_scope_clause(stream, query, scope, &mut bindings, &watermark_ph);
    if !scope_clause.is_empty() {
        clauses.push(format!("({scope_clause})"));
    }
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM agenturm_observations AS o WHERE {})",
        clauses.join(" AND ")
    );
    let mut statement = connection.prepare(&sql)?;
    Ok(statement.query_row(params_from_iter(bindings.iter().cloned()), |row| row.get(0))?)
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
    stream: &UsageStream,
    trace_id: &str,
    watermark: i64,
    capacity: usize,
) -> Result<Vec<TraceMember>> {
    let mut clauses = Vec::new();
    let mut bindings = Vec::<Value>::new();
    let bind = |bindings: &mut Vec<Value>, value: Value| -> String {
        bindings.push(value);
        format!("?{}", bindings.len())
    };
    clauses.push(format!(
        "o.source_key = {}",
        bind(&mut bindings, Value::Integer(stream.source_key))
    ));
    let watermark_ph = bind(&mut bindings, Value::Integer(watermark));
    clauses.push(format!("o.history_sequence <= {watermark_ph}"));
    clauses.push(
        "o.scope = 'session' AND o.kind_code = 26 AND o.revision = 0
         AND json_extract(o.kind_json, '$.kind') = 'trace_span'
         AND o.event_id = 'otlp:' || json_extract(o.kind_json, '$.trace_id')
             || ':' || json_extract(o.kind_json, '$.span_id')"
            .into(),
    );
    clauses.push(format!(
        "json_extract(o.kind_json, '$.trace_id') = {}",
        bind(&mut bindings, Value::Text(trace_id.to_owned()))
    ));
    let scope_clause = structural_scope_clause(stream, query, scope, &mut bindings, &watermark_ph);
    if !scope_clause.is_empty() {
        clauses.push(format!("({scope_clause})"));
    }
    let limit_ph = bind(
        &mut bindings,
        Value::Integer(
            i64::try_from(capacity + 1)
                .map_err(|_| StoreError::Invalid("trace membership limit is invalid"))?,
        ),
    );
    let sql = format!(
        "SELECT o.kind_json, o.kind_code, o.state_code,
                CASE WHEN summary.history_sequence <= {watermark_ph} THEN summary.kind_json END,
                CASE WHEN summary.history_sequence <= {watermark_ph} THEN summary.kind_code END,
                CASE WHEN summary.history_sequence <= {watermark_ph} THEN summary.state_code END,
                CASE WHEN usage.history_sequence <= {watermark_ph} THEN usage.kind_json END,
                CASE WHEN usage.history_sequence <= {watermark_ph} THEN usage.kind_code END,
                CASE WHEN usage.history_sequence <= {watermark_ph} THEN usage.state_code END,
                CASE WHEN cost.history_sequence <= {watermark_ph} THEN cost.kind_json END,
                CASE WHEN cost.history_sequence <= {watermark_ph} THEN cost.kind_code END,
                CASE WHEN cost.history_sequence <= {watermark_ph} THEN cost.state_code END,
                ss.session_id
         FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_trace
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
          AND cost.turn_id IS o.turn_id AND cost.worker_id IS o.worker_id
         WHERE {}
         ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC
         LIMIT {limit_ph}",
        clauses.join(" AND ")
    );
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map(params_from_iter(bindings.iter().cloned()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, Option<i64>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<i64>>(4)?,
            row.get::<_, Option<i64>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, Option<i64>>(7)?,
            row.get::<_, Option<i64>>(8)?,
            row.get::<_, Option<String>>(9)?,
            row.get::<_, Option<i64>>(10)?,
            row.get::<_, Option<i64>>(11)?,
            row.get::<_, Option<Vec<u8>>>(12)?,
        ))
    })?;
    let mut members = Vec::with_capacity(capacity);
    for row in rows {
        let member = member_row(row?)?;
        members.push(member);
    }
    Ok(members)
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

fn query_trace_window(
    connection: &Connection,
    query: &UsageHistoryQuery,
    first: u64,
    cutoff: u64,
    watermark: i64,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    native: &[NativeEvidence; USAGE_DAYS],
    totals: &mut DailyTelemetry,
) -> Result<()> {
    let scope = ScopeFilter::new(connection, query)?;
    let (candidates, cutoff_time) = query_structural_candidates(
        connection,
        query,
        first,
        cutoff,
        query.end_unix_ns,
        watermark,
        allowed_sources,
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
        if trace_exists_later(
            connection,
            query,
            &scope,
            &stream,
            &group.trace_id,
            query.end_unix_ns,
            watermark,
        )? {
            continue;
        }
        let capacity = remaining.min(MAX_PER_TRACE);
        let (group_members, complete) = if capacity == 0 {
            (Vec::new(), false)
        } else {
            let rows = query_trace_members(
                connection,
                query,
                &scope,
                &stream,
                &group.trace_id,
                watermark,
                capacity,
            )?;
            let complete = rows.len() <= capacity;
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
    Ok(())
}

fn query_log_window(
    connection: &Connection,
    query: &UsageHistoryQuery,
    first: u64,
    cutoff: u64,
    watermark: i64,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    native: &[NativeEvidence; USAGE_DAYS],
    totals: &mut DailyTelemetry,
) -> Result<()> {
    let scope = ScopeFilter::new(connection, query)?;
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
    let lower = first.max(cutoff);
    clauses.push(format!(
        "o.observed_at_unix_ns >= {} AND o.observed_at_unix_ns < {}",
        bind(&mut bindings, Value::Integer(lower as i64)),
        bind(&mut bindings, Value::Integer(query.end_unix_ns as i64))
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
            let mut placeholders = Vec::new();
            for source in allowed {
                placeholders.push(bind(
                    &mut bindings,
                    Value::Blob(source.as_str().as_bytes().to_vec()),
                ));
            }
            clauses.push(format!("s.source_id IN ({})", placeholders.join(", ")));
        }
    }
    if let Some(filter_source) = scope.source_filter.as_deref() {
        match query.session_id.as_deref() {
            Some(_) if scope.native_source_key.is_some() && scope.native_session_key.is_some() => {
                bindings.push(Value::Blob(filter_source.as_bytes().to_vec()));
                let own_source_ph = bindings.len();
                bindings.push(Value::Text(filter_source.to_owned()));
                let target_ph = bindings.len();
                bindings.push(Value::Integer(
                    scope.native_source_key.expect("native source"),
                ));
                let anchor_source_ph = bindings.len();
                bindings.push(Value::Integer(
                    scope.native_session_key.expect("native session"),
                ));
                let anchor_session_ph = bindings.len();
                clauses.push(format!(
                    "(s.source_id = ?{own_source_ph}
                      OR (json_extract(o.kind_json, '$.target_source_id') = ?{target_ph}
                          AND EXISTS (SELECT 1 FROM agenturm_observations AS anchor
                             WHERE anchor.source_key = ?{anchor_source_ph}
                               AND anchor.session_key = ?{anchor_session_ph}
                               AND anchor.scope = 'session'
                               AND anchor.history_sequence <= {watermark_ph}
                               AND anchor.kind_code <> 26
                               AND (o.turn_id IS NULL OR (anchor.turn_id = o.turn_id
                                    AND anchor.worker_id IS o.worker_id)))))"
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
    let limit_ph = bind(
        &mut bindings,
        Value::Integer(
            i64::try_from(MAX_LOGS + 1)
                .map_err(|_| StoreError::Invalid("activity log limit is invalid"))?,
        ),
    );
    let sql = format!(
        "SELECT o.observed_at_unix_ns, ss.session_id,
                length(CAST(o.kind_json AS BLOB)), o.kind_json, o.kind_code, o.state_code
         FROM agenturm_observations AS o
         JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE {}
         ORDER BY o.observed_at_unix_ns DESC, CAST(s.source_id AS TEXT), o.event_id
         LIMIT {limit_ph}",
        clauses.join(" AND ")
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(bindings.iter().cloned()))?;
    for index in 0..=MAX_LOGS {
        let Some(row) = rows.next()? else {
            break;
        };
        let observed_at: i64 = row.get(0)?;
        let observed_at = u64::try_from(observed_at)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        let day = day_index(observed_at, first)?;
        if index == MAX_LOGS {
            totals.partial_before_day = Some(
                totals
                    .partial_before_day
                    .map_or(day, |earlier| earlier.max(day)),
            );
            break;
        }
        let session_bytes: Option<Vec<u8>> = row.get(1)?;
        let session = session_bytes.map(decode_stored_session).transpose()?;
        let length: i64 = row.get(2)?;
        let length = usize::try_from(length)
            .map_err(|_| StoreError::Invalid("stored observation kind length is invalid"))?;
        if length > MAX_KIND_JSON_BYTES {
            return Err(StoreError::Invalid(
                "stored observation kind exceeds byte limit",
            ));
        }
        let json: String = row.get(3)?;
        if json.len() != length {
            return Err(StoreError::Invalid(
                "stored observation kind length is invalid",
            ));
        }
        let kind_code: i64 = row.get(4)?;
        let state_code: Option<i64> = row.get(5)?;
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
) -> Result<DailyTelemetry> {
    let mut totals = DailyTelemetry {
        traces: std::array::from_fn(|_| DayTraceReports::default()),
        logs: std::array::from_fn(|_| DayLogReports::default()),
        combined: std::array::from_fn(|_| DayCombined::default()),
        partial_before_day: None,
        membership_limited: false,
    };
    query_trace_window(
        connection,
        query,
        first,
        cutoff,
        watermark,
        allowed_sources,
        native,
        &mut totals,
    )?;
    query_log_window(
        connection,
        query,
        first,
        cutoff,
        watermark,
        allowed_sources,
        native,
        &mut totals,
    )?;
    Ok(totals)
}

pub(super) fn query_usage_history(
    connection: &Connection,
    query: &UsageHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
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
        let (mut counters, truncated_day) =
            query_raw_usage(connection, query, first, cutoff, watermark, allowed_sources)?;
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
