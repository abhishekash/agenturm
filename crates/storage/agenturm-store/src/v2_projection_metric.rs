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

fn catalog(
    connection: &Connection,
    source: Option<&ExtensionId>,
    snapshot: agenturm_kernel::ReadSnapshot,
    watermark: i64,
    selection: CatalogSelection<'_>,
) -> Result<MetricHistoryPage> {
    let CatalogSelection {
        after,
        search,
        limit,
        allowed_sources,
    } = selection;
    let mut bindings = Vec::<Value>::new();
    let push = |bindings: &mut Vec<Value>, value: Value| -> String {
        bindings.push(value);
        format!("?{}", bindings.len())
    };
    let watermark_ph = push(&mut bindings, Value::Integer(watermark));
    let source_filter = match source {
        Some(source) => format!(
            "AND s.source_id = {}",
            push(
                &mut bindings,
                Value::Blob(source.as_str().as_bytes().to_vec())
            )
        ),
        None => String::new(),
    };
    let cursor_filter = match after {
        Some(item) => format!(
            "AND (s.source_id, json_extract(o.kind_json, '$.series.id')) > ({}, {})",
            push(
                &mut bindings,
                Value::Blob(item.series.source_id.as_str().as_bytes().to_vec())
            ),
            push(&mut bindings, Value::Text(item.series.series_id.clone()))
        ),
        None => String::new(),
    };
    let allowed_filter = match allowed_sources {
        Some(allowed) if allowed.is_empty() => "AND 0".to_owned(),
        Some(allowed) => {
            let mut placeholders = Vec::new();
            for source in allowed {
                placeholders.push(push(
                    &mut bindings,
                    Value::Blob(source.as_str().as_bytes().to_vec()),
                ));
            }
            format!("AND s.source_id IN ({})", placeholders.join(", "))
        }
        None => String::new(),
    };
    let search_filter = match search {
        Some(term) => {
            let p = push(&mut bindings, Value::Text(term.to_owned()));
            format!(
                "AND (instr(lower(CAST(source_id AS TEXT)), lower({p})) > 0
                  OR instr(lower(json_extract(metadata, '$.name')), lower({p})) > 0
                  OR instr(lower(json_extract(metadata, '$.service')), lower({p})) > 0
                  OR instr(lower(json_extract(metadata, '$.kind')), lower({p})) > 0
                  OR instr(lower(json_extract(metadata, '$.unit')), lower({p})) > 0
                  OR instr(lower(json_extract(metadata, '$.scope')), lower({p})) > 0
                  OR instr(lower(description), lower({p})) > 0)"
            )
        }
        None => String::new(),
    };
    let limit_ph = push(
        &mut bindings,
        Value::Integer(
            i64::try_from(limit + 1)
                .map_err(|_| StoreError::Invalid("metric page limit is invalid"))?,
        ),
    );
    let sql = format!(
        "WITH series AS (
            SELECT o.source_key AS source_key, s.source_id AS source_id,
                   json_extract(o.kind_json, '$.series.id') AS series_id,
                   json_extract(o.kind_json, '$.series') AS metadata,
                   MAX(o.observed_at_unix_ns) AS latest_unix_ns
            FROM agenturm_observations AS o
            JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
            WHERE o.kind_code = 13 AND o.history_sequence <= {watermark_ph}
              {source_filter}
              {cursor_filter}
              {allowed_filter}
            GROUP BY o.source_key, series_id
        ),
        catalog AS (
            SELECT series.source_key, series.source_id, series.series_id,
                   series.metadata, series.latest_unix_ns,
                   (SELECT json_extract(d.kind_json, '$.description')
                    FROM agenturm_observations AS d
                    WHERE d.kind_code = 12
                      AND d.source_key = series.source_key
                      AND json_extract(d.kind_json, '$.series_id') = series.series_id
                      AND d.history_sequence <= {watermark_ph}
                    ORDER BY d.history_sequence DESC LIMIT 1) AS description
            FROM series
        )
        SELECT source_id, series_id, metadata, latest_unix_ns, description
        FROM catalog
        WHERE 1 = 1 {search_filter}
        ORDER BY source_id, series_id
        LIMIT {limit_ph}"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut cursor = statement.query(params_from_iter(bindings.iter().cloned()))?;
    let mut entries = Vec::with_capacity(limit);
    let mut has_more = false;
    while let Some(row) = cursor.next()? {
        if entries.len() == limit {
            has_more = true;
            break;
        }
        let source_id = decode_stored_source(row.get::<_, Vec<u8>>(0)?)?;
        let source_id = ExtensionId::parse(source_id)
            .map_err(|_| StoreError::Invalid("stored metric source is invalid"))?;
        let series_id: String = row.get(1)?;
        let key = MetricSeriesKey {
            source_id,
            series_id,
        };
        let metadata: String = row.get(2)?;
        if metadata.len() > MAX_KIND_JSON_BYTES {
            return Err(StoreError::Invalid("stored metric series is invalid"));
        }
        let series: MetricSeries = serde_json::from_str(&metadata)?;
        if series.id != key.series_id || !series.is_valid() {
            return Err(StoreError::Invalid("stored metric series is invalid"));
        }
        let description: Option<String> = row.get(4)?;
        if description
            .as_deref()
            .is_some_and(|description| !valid_metric_description(description))
        {
            return Err(StoreError::Invalid("stored metric description is invalid"));
        }
        let latest: i64 = row.get(3)?;
        let latest_unix_ns = u64::try_from(latest)
            .map_err(|_| StoreError::Invalid("stored metric timestamp is invalid"))?;
        entries.push(MetricSeriesEntry {
            key,
            series,
            description,
            latest_unix_ns,
        });
    }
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
