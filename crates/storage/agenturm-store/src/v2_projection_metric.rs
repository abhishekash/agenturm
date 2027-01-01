//! Candidate compact metric-history projection (see `v2_projections`).

#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::{
    MAX_KIND_JSON_BYTES, decode_observation_kind, decode_stored_session, decode_stored_source,
    lookup_source_key, resolve_snapshot, with_read_fence,
};
use crate::metric_history::{
    MAX_METRIC_HISTORY_PAGE, MetricExemplarTrace, MetricHistoryPage, MetricHistoryQuery,
    MetricPointEntry, MetricPointPosition, MetricSeriesEntry, MetricSeriesKey,
    MetricSeriesPosition, valid_metric_description,
};
use crate::{MAX_EVENT_ID_BYTES, Result, StoreError, validate_identifier};
use agenturm_kernel::metric::{
    MAX_METRIC_EXEMPLARS, MetricPoint, MetricSeries, is_metric_series_id, is_metric_source,
};
use agenturm_kernel::{ExtensionId, ObservationKind as KernelObservationKind, TraceSpanIdentity};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::collections::BTreeSet;

const MAX_CATALOG_SCAN_ROWS: usize = 65_536;
const MAX_CATALOG_AUTHORIZED_SOURCES: usize = 256;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct MetricCatalogWork {
    pub(super) source_rows: usize,
    pub(super) point_rows: usize,
    pub(super) description_lookups: usize,
    pub(super) sqlite_vm_steps: usize,
}

fn record_metric_vm_steps(statement: &rusqlite::Statement<'_>, work: &mut MetricCatalogWork) {
    work.sqlite_vm_steps = work.sqlite_vm_steps.saturating_add(
        statement
            .reset_status(rusqlite::StatementStatus::VmStep)
            .max(0) as usize,
    );
}

fn validate_source(
    source: &ExtensionId,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<()> {
    if !is_metric_source(source.as_str())
        || allowed_sources.is_some_and(|allowed| !allowed.contains(source))
    {
        return Err(StoreError::Invalid("metric source is unavailable"));
    }
    Ok(())
}

fn validate_series(
    series: &MetricSeriesKey,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<()> {
    validate_source(&series.source_id, allowed_sources)?;
    if !is_metric_series_id(&series.series_id) {
        return Err(StoreError::Invalid("metric series identifier is invalid"));
    }
    Ok(())
}

fn validate_position(
    point: &MetricPointPosition,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<()> {
    validate_series(&point.series, allowed_sources)?;
    validate_identifier(&point.event_id, MAX_EVENT_ID_BYTES, "metric event ID")?;
    if point.observed_at_unix_ns == 0 || point.observed_at_unix_ns > i64::MAX as u64 {
        return Err(StoreError::Invalid(
            "metric observation timestamp is invalid",
        ));
    }
    Ok(())
}

fn validate_limit(limit: usize) -> Result<()> {
    if !(1..=MAX_METRIC_HISTORY_PAGE).contains(&limit) {
        return Err(StoreError::Invalid("metric page limit is invalid"));
    }
    Ok(())
}

struct CatalogSelection<'a> {
    after: Option<&'a MetricSeriesPosition>,
    search: Option<&'a str>,
    limit: usize,
    allowed_sources: Option<&'a BTreeSet<ExtensionId>>,
}

pub(super) fn query_metric_history(
    connection: &Connection,
    query: &MetricHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<MetricHistoryPage> {
    let mut work = MetricCatalogWork::default();
    query_metric_history_with_work(connection, query, allowed_sources, &mut work)
}

pub(super) fn query_metric_history_with_work(
    connection: &Connection,
    query: &MetricHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    work: &mut MetricCatalogWork,
) -> Result<MetricHistoryPage> {
    if let Some(source) = query.source_id() {
        validate_source(source, allowed_sources)?;
    }
    with_read_fence(connection, |connection| match query {
        MetricHistoryQuery::Series {
            source_id,
            snapshot_id,
            after,
            search,
            limit,
        } => {
            validate_limit(*limit)?;
            if search
                .as_deref()
                .is_some_and(|value| !MetricHistoryQuery::valid_search(value))
            {
                return Err(StoreError::Invalid("metric catalog search is invalid"));
            }
            if let Some(cursor) = after {
                validate_series(&cursor.series, allowed_sources)?;
                if *snapshot_id != Some(cursor.snapshot_id)
                    || &cursor.source_filter != source_id
                    || &cursor.search != search
                    || source_id
                        .as_ref()
                        .is_some_and(|source| source != &cursor.series.source_id)
                {
                    return Err(StoreError::Invalid(
                        "metric catalog cursor does not match its scope",
                    ));
                }
            }
            let (snapshot, watermark) = resolve_snapshot(connection, *snapshot_id)?;
            catalog(
                connection,
                source_id.as_ref(),
                snapshot,
                watermark,
                CatalogSelection {
                    after: after.as_ref(),
                    search: search.as_deref(),
                    limit: *limit,
                    allowed_sources,
                },
                work,
            )
        }
        MetricHistoryQuery::Points {
            series,
            snapshot_id,
            before,
            limit,
        } => {
            validate_limit(*limit)?;
            validate_series(series, allowed_sources)?;
            if let Some(cursor) = before {
                validate_position(cursor, allowed_sources)?;
                if cursor.snapshot_id != *snapshot_id || cursor.series != *series {
                    return Err(StoreError::Invalid(
                        "metric point cursor does not match its scope",
                    ));
                }
            }
            let (snapshot, watermark) = resolve_snapshot(connection, Some(*snapshot_id))?;
            points(
                connection,
                series,
                snapshot,
                watermark,
                before.as_ref(),
                *limit,
            )
        }
        MetricHistoryQuery::Exemplar {
            point,
            exemplar_index,
        } => {
            validate_position(point, allowed_sources)?;
            if *exemplar_index >= MAX_METRIC_EXEMPLARS {
                return Err(StoreError::Invalid("metric exemplar index is invalid"));
            }
            let (_, watermark) = resolve_snapshot(connection, Some(point.snapshot_id))?;
            Ok(MetricHistoryPage::Exemplar {
                trace: exemplar(connection, point, *exemplar_index, watermark)?.map(Box::new),
            })
        }
    })
}

#[derive(Clone)]
struct CatalogSource {
    source_key: i64,
    source_id: ExtensionId,
}

fn read_catalog_sources(
    connection: &Connection,
    source: Option<&ExtensionId>,
    after: Option<&MetricSeriesPosition>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    work: &mut MetricCatalogWork,
) -> Result<(Vec<CatalogSource>, bool)> {
    if let Some(source_id) = source {
        work.source_rows += 1;
        return Ok((
            lookup_source_key(connection, source_id.as_str())?
                .map(|source_key| {
                    vec![CatalogSource {
                        source_key,
                        source_id: source_id.clone(),
                    }]
                })
                .unwrap_or_default(),
            false,
        ));
    }

    let after_source = after.map(|position| position.series.source_id.as_str());
    if let Some(allowed) = allowed_sources {
        let mut sources = Vec::new();
        let mut scanned = 0usize;
        let mut limited = false;
        for source_id in allowed
            .iter()
            .filter(|source_id| after_source.is_none_or(|after| source_id.as_str() >= after))
        {
            if scanned == MAX_CATALOG_AUTHORIZED_SOURCES + 1 {
                limited = true;
                break;
            }
            scanned += 1;
            work.source_rows += 1;
            if let Some(source_key) = lookup_source_key(connection, source_id.as_str())? {
                sources.push(CatalogSource {
                    source_key,
                    source_id: source_id.clone(),
                });
            }
        }
        limited |= scanned > MAX_CATALOG_AUTHORIZED_SOURCES;
        return Ok((sources, limited));
    }

    let limit = i64::try_from(MAX_CATALOG_AUTHORIZED_SOURCES + 1)
        .map_err(|_| StoreError::Invalid("metric catalog source limit is invalid"))?;
    let (sql, bindings) = if let Some(after_source) = after_source {
        (
            "SELECT source_key, source_id FROM agenturm_v2_source_keys
             WHERE source_id >= ?1 ORDER BY source_id ASC LIMIT ?2",
            vec![
                Value::Blob(after_source.as_bytes().to_vec()),
                Value::Integer(limit),
            ],
        )
    } else {
        (
            "SELECT source_key, source_id FROM agenturm_v2_source_keys
             ORDER BY source_id ASC LIMIT ?1",
            vec![Value::Integer(limit)],
        )
    };
    let mut statement = connection.prepare_cached(sql)?;
    let mut rows = statement.query(params_from_iter(bindings.iter().cloned()))?;
    let mut sources = Vec::new();
    while let Some(row) = rows.next()? {
        let source_key: i64 = row.get(0)?;
        let source_id = decode_stored_source(row.get::<_, Vec<u8>>(1)?)?;
        let source_id = ExtensionId::parse(source_id)
            .map_err(|_| StoreError::Invalid("stored metric source is invalid"))?;
        sources.push(CatalogSource {
            source_key,
            source_id,
        });
    }
    drop(rows);
    work.source_rows += sources.len();
    record_metric_vm_steps(&statement, work);
    let limited = sources.len() > MAX_CATALOG_AUTHORIZED_SOURCES;
    sources.truncate(MAX_CATALOG_AUTHORIZED_SOURCES);
    Ok((sources, limited))
}

fn next_catalog_series_id(
    connection: &Connection,
    source_key: i64,
    after: Option<&str>,
    work: &mut MetricCatalogWork,
) -> Result<Option<String>> {
    let sql = if after.is_some() {
        "SELECT json_extract(kind_json, '$.series.id')
         FROM agenturm_observations INDEXED BY agenturm_metric_series_points
         WHERE source_key = ?1 AND kind_code = 13
           AND json_extract(kind_json, '$.series.id') > ?2
         ORDER BY json_extract(kind_json, '$.series.id') ASC LIMIT 1"
    } else {
        "SELECT json_extract(kind_json, '$.series.id')
         FROM agenturm_observations INDEXED BY agenturm_metric_series_points
         WHERE source_key = ?1 AND kind_code = 13
         ORDER BY json_extract(kind_json, '$.series.id') ASC LIMIT 1"
    };
    let mut statement = connection.prepare_cached(sql)?;
    let series_id = match after {
        Some(after) => statement
            .query_row(params![source_key, after], |row| row.get(0))
            .optional()?,
        None => statement
            .query_row(params![source_key], |row| row.get(0))
            .optional()?,
    };
    record_metric_vm_steps(&statement, work);
    Ok(series_id)
}

fn read_latest_catalog_point(
    connection: &Connection,
    source_key: i64,
    series_id: &str,
    watermark: i64,
    candidate_limit: usize,
    work: &mut MetricCatalogWork,
) -> Result<Option<(String, u64, String, i64)>> {
    let limit = i64::try_from(candidate_limit)
        .map_err(|_| StoreError::Invalid("metric catalog point limit is invalid"))?;
    let mut statement = connection.prepare_cached(
        "SELECT json_extract(o.kind_json, '$.series'), o.observed_at_unix_ns,
                o.history_sequence, json_extract(o.kind_json, '$.data'),
                json_extract(o.kind_json, '$.flags')
         FROM agenturm_observations AS o INDEXED BY agenturm_metric_series_points
         WHERE o.source_key = ?1 AND o.kind_code = 13
           AND json_extract(o.kind_json, '$.series.id') = ?2
         ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC
         LIMIT ?3",
    )?;
    let mut rows = statement.query(params![source_key, series_id, limit])?;
    let mut scanned = 0usize;
    let mut latest = None;
    while let Some(row) = rows.next()? {
        scanned += 1;
        if row.get::<_, i64>(2)? <= watermark {
            latest = Some((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<i64>>(4)?.unwrap_or(0),
            ));
            break;
        }
    }
    drop(rows);
    work.point_rows = work.point_rows.saturating_add(scanned);
    record_metric_vm_steps(&statement, work);
    let Some((metadata, observed_at, data, flags)) = latest else {
        if scanned == candidate_limit {
            return Err(StoreError::Invalid(
                "metric catalog exceeds its bounded point work budget; narrow the query",
            ));
        }
        return Ok(None);
    };
    let observed_at = u64::try_from(observed_at)
        .map_err(|_| StoreError::Invalid("stored metric timestamp is invalid"))?;
    Ok(Some((metadata, observed_at, data, flags)))
}

fn catalog(
    connection: &Connection,
    source: Option<&ExtensionId>,
    snapshot: agenturm_kernel::ReadSnapshot,
    watermark: i64,
    selection: CatalogSelection<'_>,
    work: &mut MetricCatalogWork,
) -> Result<MetricHistoryPage> {
    let CatalogSelection {
        after,
        search,
        limit,
        allowed_sources,
    } = selection;
    let (sources, source_scan_limited) =
        read_catalog_sources(connection, source, after, allowed_sources, work)?;
    let needle = search.map(str::to_ascii_lowercase);
    let mut entries = Vec::with_capacity(limit + 1);
    let mut budget_exceeded = false;

    'sources: for catalog_source in sources {
        let mut series_after = after
            .filter(|position| position.series.source_id == catalog_source.source_id)
            .map(|position| position.series.series_id.clone());
        loop {
            if work.point_rows > MAX_CATALOG_SCAN_ROWS {
                budget_exceeded = true;
                break 'sources;
            }
            let Some(series_id) = next_catalog_series_id(
                connection,
                catalog_source.source_key,
                series_after.as_deref(),
                work,
            )?
            else {
                break;
            };
            series_after = Some(series_id.clone());

            let remaining = MAX_CATALOG_SCAN_ROWS.saturating_sub(work.point_rows);
            if remaining == 0 {
                budget_exceeded = true;
                break 'sources;
            }
            let latest = read_latest_catalog_point(
                connection,
                catalog_source.source_key,
                &series_id,
                watermark,
                remaining,
                work,
            )?;
            let Some((metadata, latest_unix_ns, latest_data, latest_flags)) = latest else {
                if budget_exceeded {
                    break 'sources;
                }
                continue;
            };
            if metadata.len() > MAX_KIND_JSON_BYTES {
                return Err(StoreError::Invalid("stored metric series is invalid"));
            }
            let series: MetricSeries = serde_json::from_str(&metadata)?;
            if series.id != series_id || !series.is_valid() {
                return Err(StoreError::Invalid("stored metric series is invalid"));
            }
            let key = MetricSeriesKey {
                source_id: catalog_source.source_id.clone(),
                series_id,
            };
            let description = read_metric_description(
                connection,
                catalog_source.source_key,
                &key.series_id,
                watermark,
                work,
            )?;
            if description
                .as_deref()
                .is_some_and(|description| !valid_metric_description(description))
            {
                return Err(StoreError::Invalid("stored metric description is invalid"));
            }
            if let Some(needle) = needle.as_deref() {
                let metadata: serde_json::Value = serde_json::from_str(&metadata)?;
                let matches = |value: Option<&str>| {
                    value.is_some_and(|value| value.to_ascii_lowercase().contains(needle))
                };
                if !matches(Some(key.source_id.as_str()))
                    && !matches(metadata.get("name").and_then(serde_json::Value::as_str))
                    && !matches(metadata.get("service").and_then(serde_json::Value::as_str))
                    && !matches(metadata.get("kind").and_then(serde_json::Value::as_str))
                    && !matches(metadata.get("unit").and_then(serde_json::Value::as_str))
                    && !matches(metadata.get("scope").and_then(serde_json::Value::as_str))
                    && !matches(description.as_deref())
                {
                    continue;
                }
            }
            let data: agenturm_kernel::metric::MetricData = serde_json::from_str(&latest_data)
                .map_err(|_| StoreError::Invalid("stored metric latest value is invalid"))?;
            let flags = u32::try_from(latest_flags)
                .map_err(|_| StoreError::Invalid("stored metric latest flags are invalid"))?;
            entries.push(MetricSeriesEntry {
                key,
                series,
                description,
                latest_unix_ns,
                latest_value: Some(
                    agenturm_kernel::retained_history::MetricLatestValue::from_data_with_flags(
                        &data, flags,
                    ),
                ),
            });
            if entries.len() == limit + 1 {
                break 'sources;
            }
        }
    }
    if budget_exceeded || (source_scan_limited && entries.len() <= limit) {
        return Err(StoreError::Invalid(
            "metric catalog exceeds its bounded source or point work budget; narrow the query",
        ));
    }
    let has_more = entries.len() > limit;
    entries.truncate(limit);
    let next = entries
        .last()
        .filter(|_| has_more)
        .map(|entry| MetricSeriesPosition {
            series: entry.key.clone(),
            snapshot_id: snapshot,
            source_filter: source.cloned(),
            search: search.map(str::to_owned),
        });
    Ok(MetricHistoryPage::Series {
        snapshot_id: snapshot,
        rows: entries,
        next,
    })
}

fn read_metric_description(
    connection: &Connection,
    source_key: i64,
    series_id: &str,
    watermark: i64,
    work: &mut MetricCatalogWork,
) -> Result<Option<String>> {
    let mut statement = connection.prepare_cached(
        "SELECT json_extract(kind_json, '$.description')
         FROM agenturm_observations INDEXED BY agenturm_metric_descriptions_by_series
         WHERE source_key = ?1 AND kind_code = 12
           AND json_extract(kind_json, '$.series_id') = ?2
           AND history_sequence <= ?3
         ORDER BY history_sequence DESC LIMIT 1",
    )?;
    let description = statement
        .query_row(params![source_key, series_id, watermark], |row| row.get(0))
        .optional()?;
    work.description_lookups += 1;
    record_metric_vm_steps(&statement, work);
    Ok(description)
}

fn points(
    connection: &Connection,
    series: &MetricSeriesKey,
    snapshot: agenturm_kernel::ReadSnapshot,
    watermark: i64,
    before: Option<&MetricPointPosition>,
    limit: usize,
) -> Result<MetricHistoryPage> {
    let Some(source_key) = lookup_source_key(connection, series.source_id.as_str())? else {
        return Ok(MetricHistoryPage::Points {
            snapshot_id: snapshot,
            rows: Vec::new(),
            next: None,
        });
    };
    let mut statement = connection.prepare(
        "SELECT o.event_id, o.observed_at_unix_ns,
                length(CAST(o.kind_json AS BLOB)), o.kind_json,
                o.kind_code, o.state_code
         FROM agenturm_observations AS o
         WHERE o.source_key = ?1 AND o.kind_code = 13
           AND json_extract(o.kind_json, '$.series.id') = ?2
           AND o.history_sequence <= ?3
           AND (?4 IS NULL OR (o.observed_at_unix_ns, o.event_id) < (?4, ?5))
         ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC
         LIMIT ?6",
    )?;
    let limit_plus_one = i64::try_from(limit + 1)
        .map_err(|_| StoreError::Invalid("metric page limit is invalid"))?;
    let mut rows = statement.query(params![
        source_key,
        series.series_id,
        watermark,
        before.map(|point| point.observed_at_unix_ns as i64),
        before.map(|point| point.event_id.as_str()),
        limit_plus_one,
    ])?;
    let mut entries = Vec::with_capacity(limit);
    let mut has_more = false;
    while let Some(row) = rows.next()? {
        if entries.len() == limit {
            has_more = true;
            break;
        }
        let event_id: String = row.get(0)?;
        let observed_at: i64 = row.get(1)?;
        let observed_at_unix_ns = u64::try_from(observed_at)
            .map_err(|_| StoreError::Invalid("stored metric timestamp is invalid"))?;
        let position = MetricPointPosition {
            series: series.clone(),
            snapshot_id: snapshot,
            observed_at_unix_ns,
            event_id,
        };
        let length: i64 = row.get(2)?;
        let length = usize::try_from(length)
            .map_err(|_| StoreError::Invalid("stored metric point is invalid"))?;
        if length > MAX_KIND_JSON_BYTES {
            return Err(StoreError::Invalid(
                "stored observation kind exceeds byte limit",
            ));
        }
        let json: String = row.get(3)?;
        if json.len() != length {
            return Err(StoreError::Invalid("stored metric point is invalid"));
        }
        let kind_code: i64 = row.get(4)?;
        let state_code: Option<i64> = row.get(5)?;
        entries.push(MetricPointEntry {
            point: read_point_row(kind_code, state_code, &json, &position)?,
            position,
        });
    }
    let next = entries
        .last()
        .filter(|_| has_more)
        .map(|entry| entry.position.clone());
    Ok(MetricHistoryPage::Points {
        snapshot_id: snapshot,
        rows: entries,
        next,
    })
}

fn read_point_row(
    kind_code: i64,
    state_code: Option<i64>,
    json: &str,
    position: &MetricPointPosition,
) -> Result<MetricPoint> {
    let kind = decode_observation_kind(kind_code, state_code, json)
        .map_err(|_| StoreError::Invalid("stored metric point does not match its position"))?;
    let KernelObservationKind::MetricPoint(point) = kind else {
        return Err(StoreError::Invalid("stored metric point is invalid"));
    };
    if point.series.id != position.series.series_id
        || !point.is_valid_at(position.observed_at_unix_ns)
        || !point.matches_event(&position.event_id, position.observed_at_unix_ns)
    {
        return Err(StoreError::Invalid(
            "stored metric point does not match its position",
        ));
    }
    Ok(point)
}

type RawExemplarTraceRow = (
    Option<Vec<u8>>,
    Option<String>,
    Option<String>,
    i64,
    String,
    i64,
    Option<i64>,
);

fn exemplar(
    connection: &Connection,
    position: &MetricPointPosition,
    index: usize,
    watermark: i64,
) -> Result<Option<MetricExemplarTrace>> {
    let source = &position.series.source_id;
    let Some(source_key) = lookup_source_key(connection, source.as_str())? else {
        return Ok(None);
    };
    let row: Option<(i64, String, i64, Option<i64>)> = connection
        .query_row(
            "SELECT length(CAST(o.kind_json AS BLOB)), o.kind_json,
                    o.kind_code, o.state_code
             FROM agenturm_observations AS o
             WHERE o.source_key = ?1 AND o.event_id = ?2 AND o.revision = 0
               AND o.observed_at_unix_ns = ?3 AND o.history_sequence <= ?4",
            params![
                source_key,
                position.event_id,
                position.observed_at_unix_ns as i64,
                watermark
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((length, json, kind_code, state_code)) = row else {
        return Ok(None);
    };
    let length = usize::try_from(length)
        .map_err(|_| StoreError::Invalid("stored metric point is invalid"))?;
    if length > MAX_KIND_JSON_BYTES {
        return Err(StoreError::Invalid(
            "stored observation kind exceeds byte limit",
        ));
    }
    if json.len() != length {
        return Err(StoreError::Invalid("stored metric point is invalid"));
    }
    let point = read_point_row(kind_code, state_code, &json, position)?;
    let Some(exemplar) = point.exemplars.get(index) else {
        return Ok(None);
    };
    let (Some(trace), Some(span)) = (&exemplar.trace_id, &exemplar.span_id) else {
        return Ok(None);
    };
    let event_id = format!("otlp:{trace}:{span}");
    let retained: Option<RawExemplarTraceRow> = connection
        .query_row(
            "SELECT ss.session_id, o.turn_id, o.worker_id,
                    length(CAST(o.kind_json AS BLOB)), o.kind_json,
                    o.kind_code, o.state_code
             FROM agenturm_observations AS o
             LEFT JOIN agenturm_v2_session_keys AS ss
               ON ss.session_key = o.session_key AND ss.source_key = o.source_key
             WHERE o.source_key = ?1 AND o.event_id = ?2 AND o.revision = 0
               AND o.scope = 'session' AND o.history_sequence <= ?3",
            params![source_key, event_id, watermark],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((session_bytes, turn_id, worker_id, length, json, kind_code, state_code)) = retained
    else {
        return Ok(None);
    };
    let Some(session_bytes) = session_bytes else {
        return Ok(None);
    };
    let session_id = decode_stored_session(session_bytes)?;
    let length =
        usize::try_from(length).map_err(|_| StoreError::Invalid("stored trace span is invalid"))?;
    if length > MAX_KIND_JSON_BYTES {
        return Err(StoreError::Invalid(
            "stored observation kind exceeds byte limit",
        ));
    }
    if json.len() != length {
        return Err(StoreError::Invalid("stored trace span is invalid"));
    }
    let kind = decode_observation_kind(kind_code, state_code, &json)?;
    let KernelObservationKind::TraceSpan(body) = kind else {
        return Ok(None);
    };
    let identity = TraceSpanIdentity {
        trace_id: body.trace_id.clone(),
        span_id: body.span_id.clone(),
    };
    if !identity.is_valid() || !identity.matches_event("otlp:", &event_id) {
        return Ok(None);
    }
    Ok(Some(MetricExemplarTrace {
        snapshot_id: position.snapshot_id,
        source_id: source.clone(),
        session_id,
        turn_id,
        worker_id,
        span: body,
    }))
}
