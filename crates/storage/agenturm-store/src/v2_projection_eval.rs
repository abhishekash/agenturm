//! Candidate compact evaluation projection and content-grant evidence readers
//! (see `v2_projections`).

#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use super::{
    ProjectionContentGrant, Result, StoreError, decode_stored_session, lookup_source_key,
    resolve_snapshot, with_read_fence,
};
use crate::MAX_PROMPT_REFERENCES;
use crate::content_grant::{
    CodexOperationEvidence, CodexOperationSelection, ContentGrantScope, ContentKind, MetadataGrant,
    MetadataGrantScope, UserTextEvidence,
};
use crate::eval_detail::{
    EvalDetailRecord, EvalDetailSelection, EvalFindingSelection, EvalResultDetail,
    eval_detail_grant_scope,
};
use crate::eval_inventory::{
    EvalInventory, EvalInventoryQuery, EvalInventoryRow, EvaluationMetadata,
};
use crate::eval_outcome::{
    EvalImportReport, EvalOutcome, EvalPage, EvalQuery, MAX_EVAL_OUTCOMES, RetainedEvalOutcome,
    SelectedEvalPage, SelectedEvalQuery, valid_trace_id,
};
use crate::v2_admission;
use agenturm_kernel::{ExtensionId, ReadSnapshot};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const EVAL_OUTCOME_TABLE_SQL: &str = "CREATE TABLE agenturm_eval_outcomes (
    trace_source_id TEXT NOT NULL,
    trace_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(typeof(revision) = 'integer' AND revision > 0),
    outcome_digest BLOB NOT NULL CHECK(length(outcome_digest)=32),
    outcome_json TEXT,
    PRIMARY KEY (trace_source_id,trace_id,revision),
    UNIQUE (trace_source_id,trace_id,outcome_digest)
) WITHOUT ROWID";
const MAX_EVAL_OUTCOME_JSON_BYTES: usize = 128 * 1024;
const MAX_EVAL_INVENTORY_TRACE_KEYS: usize = 1_024;
const MAX_EVAL_INVENTORY_ROW_BYTES: usize = 2 * 1024 * 1024;

fn table_exists(connection: &Connection, name: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )?)
}

type RawCodexEvidenceRow = (String, String, String, i64, Option<String>, Option<i64>);

fn kind_str(kind: ContentKind) -> &'static str {
    match kind {
        ContentKind::PiUserText => "pi.user_text",
        ContentKind::PiEditDetail => "pi.edit_detail",
        ContentKind::PiMcpDetail => "pi.mcp_payload",
        ContentKind::ClaudeMcpPayload => "claude.mcp_payload",
        ContentKind::CodexUserText => "codex.user_text",
        ContentKind::ClaudeUserText => "claude.user_text",
        ContentKind::KiroUserText => "kiro.user_text",
        ContentKind::OpenCodeUserText => "opencode.user_text",
        ContentKind::GenericUserText => "generic.user_text",
        ContentKind::OpenCodeAssistantText => "opencode.assistant_text",
        ContentKind::CodexMcpPayload => "codex.mcp_payload",
        ContentKind::CodexEditDetail => "codex.edit_detail",
        ContentKind::ClaudeEditDetail => "claude.edit_detail",
        ContentKind::OpenCodeEditDetail => "opencode.edit_detail",
        ContentKind::CodexCommandDetail => "codex.command_detail",
        ContentKind::TelemetrySpanPayload => "telemetry.span_payload",
        ContentKind::EvalResultDetail => "eval.result_detail",
        ContentKind::TelemetryLogText => "telemetry.log_text",
    }
}

pub(super) fn install_projection_schema(connection: &Connection) -> Result<()> {
    if !table_exists(connection, "agenturm_content_grants")? {
        crate::content_grant::create_schema(connection, crate::SCHEMA_VERSION)?;
    }
    if !table_exists(connection, "agenturm_eval_outcomes")? {
        connection.execute_batch(EVAL_OUTCOME_TABLE_SQL)?;
    }
    if !table_exists(connection, "agenturm_eval_details")?
        || !table_exists(connection, "agenturm_eval_detail_admissions")?
    {
        crate::eval_detail::create_schema(connection)?;
    }
    connection.execute(
        "INSERT INTO agenturm_store_meta(key, value)
         VALUES ('history_identity', lower(hex(randomblob(16))))
         ON CONFLICT(key) DO NOTHING",
        [],
    )?;
    Ok(())
}

fn history_identity(connection: &Connection) -> Result<String> {
    let identity = connection
        .query_row(
            "SELECT CASE WHEN typeof(value) = 'text' AND length(CAST(value AS BLOB)) = 32
                         THEN value ELSE '' END
             FROM agenturm_store_meta WHERE key = 'history_identity'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    identity
        .filter(|value| {
            value.len() == 32
                && value
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
        .ok_or(StoreError::Invalid("history identity is unavailable"))
}

fn retained_trace(
    connection: &Connection,
    source_key: Option<i64>,
    trace_id: &str,
    watermark: Option<i64>,
) -> Result<bool> {
    let Some(source_key) = source_key else {
        return Ok(false);
    };
    Ok(connection.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM agenturm_observations AS o
            WHERE o.source_key = ?1 AND o.scope = 'session'
              AND o.kind_code = 26
              AND json_extract(o.kind_json, '$.kind') = 'trace_span'
              AND json_extract(o.kind_json, '$.trace_id') = ?2
              AND (?3 IS NULL OR o.history_sequence <= ?3)
         )",
        params![source_key, trace_id, watermark],
        |row| row.get(0),
    )?)
}

fn detail_metadata(connection: &Connection) -> Result<(String, Option<ReadSnapshot>)> {
    if !table_exists(connection, "agenturm_eval_details")?
        || !table_exists(connection, "agenturm_eval_detail_admissions")?
    {
        return Ok(("NULL".to_owned(), None));
    }
    let (snapshot, _) = resolve_snapshot(connection, None)?;
    Ok((
        "(SELECT admission.receipt_id FROM agenturm_eval_details d
            JOIN agenturm_eval_detail_admissions AS admission
                ON admission.sequence=d.admitted_sequence AND admission.trace_source_id=d.trace_source_id
            WHERE d.trace_source_id=e.trace_source_id AND d.trace_id=e.trace_id
              AND d.revision=e.revision AND d.detail_json IS NOT NULL)"
            .to_owned(),
        Some(snapshot),
    ))
}

fn detail_selection(
    snapshot: Option<ReadSnapshot>,
    receipt_id: Option<String>,
    source: &ExtensionId,
    trace: &str,
    revision: u64,
) -> Option<EvalDetailSelection> {
    Some(EvalDetailSelection {
        trace_source_id: source.clone(),
        trace_id: trace.into(),
        revision,
        receipt_id: receipt_id?,
        snapshot_id: snapshot?,
    })
}

fn decode_outcome(content: &str, trace_id: &str) -> Result<EvalOutcome> {
    if content.len() > MAX_EVAL_OUTCOME_JSON_BYTES {
        return Err(StoreError::Invalid("stored evaluation metadata is invalid"));
    }
    let outcome: EvalOutcome = serde_json::from_str(content)
        .map_err(|_| StoreError::Invalid("stored evaluation metadata is invalid"))?;
    outcome.validate()?;
    if outcome.trace_id != trace_id {
        return Err(StoreError::Invalid(
            "stored evaluation trace identity differs",
        ));
    }
    Ok(outcome)
}

pub(super) fn query_eval_outcomes(
    connection: &Connection,
    source: &ExtensionId,
    query: &EvalQuery,
) -> Result<EvalPage> {
    with_read_fence(connection, |connection| {
        query_eval_outcomes_in(connection, source, query)
    })
}

fn query_eval_outcomes_in(
    connection: &Connection,
    source: &ExtensionId,
    query: &EvalQuery,
) -> Result<EvalPage> {
    let (trace, before, after, limit) = match query {
        EvalQuery::Latest {
            after_trace_id,
            limit,
        } => (None, None, after_trace_id.as_deref(), *limit),
        EvalQuery::History {
            trace_id,
            before_revision,
            limit,
        } => (Some(trace_id.as_str()), *before_revision, None, *limit),
    };
    if !source.as_str().starts_with("otlp.")
        || !(1..=256).contains(&limit)
        || trace.is_some_and(|id| !valid_trace_id(id))
        || after.is_some_and(|id| !valid_trace_id(id))
        || before.is_some_and(|revision| revision == 0 || revision > i64::MAX as u64)
    {
        return Err(StoreError::Invalid("invalid evaluation page selection"));
    }
    let mut page = EvalPage {
        outcomes: Vec::new(),
        next_trace_id: None,
        next_before_revision: None,
    };
    if !table_exists(connection, "agenturm_eval_outcomes")? {
        return Ok(page);
    }
    let (detail_flag, snapshot) = detail_metadata(connection)?;
    let source_key = lookup_source_key(connection, source.as_str())?;
    if source_key.is_none() {
        return Ok(page);
    }
    let source_key = source_key.expect("source key present");
    let before = before
        .map(|revision| {
            i64::try_from(revision)
                .map_err(|_| StoreError::Invalid("invalid evaluation page selection"))
        })
        .transpose()?;
    let limit_plus_one = i64::try_from(limit + 1)
        .map_err(|_| StoreError::Invalid("invalid evaluation page selection"))?;
    let sql = format!(
        "SELECT e.trace_id, e.revision, e.outcome_json, {detail_flag}
         FROM agenturm_eval_outcomes e
         WHERE e.trace_source_id = ?1 AND e.outcome_json IS NOT NULL
           AND (?2 IS NULL OR e.trace_id = ?2)
           AND (?3 IS NULL OR e.revision < ?3)
           AND (?4 IS NULL OR e.trace_id > ?4)
           AND (?2 IS NOT NULL OR e.revision = (
                SELECT MAX(newest.revision) FROM agenturm_eval_outcomes newest
                WHERE newest.trace_source_id = e.trace_source_id
                  AND newest.trace_id = e.trace_id))
           AND EXISTS (
                SELECT 1 FROM agenturm_observations o
                WHERE o.source_key = ?6 AND o.scope = 'session'
                  AND o.kind_code = 26
                  AND json_extract(o.kind_json, '$.kind') = 'trace_span'
                  AND json_extract(o.kind_json, '$.trace_id') = e.trace_id)
         ORDER BY e.trace_id ASC, e.revision DESC LIMIT ?5"
    );
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map(
        params![
            source.as_str(),
            trace,
            before,
            after,
            limit_plus_one,
            source_key
        ],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        },
    )?;
    for row in rows {
        let (trace_id, revision, content, receipt_id) = row?;
        if page.outcomes.len() == limit {
            if let Some(last) = page.outcomes.last() {
                if trace.is_some() {
                    page.next_before_revision = Some(last.revision);
                } else {
                    page.next_trace_id = Some(last.outcome.trace_id.clone());
                }
            }
            break;
        }
        let outcome = decode_outcome(&content, &trace_id)?;
        let revision = u64::try_from(revision)
            .map_err(|_| StoreError::Invalid("stored evaluation metadata is invalid"))?;
        page.outcomes.push(RetainedEvalOutcome {
            trace_source_id: source.clone(),
            revision,
            detail_selection: detail_selection(snapshot, receipt_id, source, &trace_id, revision),
            outcome,
        });
    }
    Ok(page)
}

pub(super) fn query_eval_inventory(
    connection: &Connection,
    query: &EvalInventoryQuery,
) -> Result<EvalInventory> {
    query.validate()?;
    with_read_fence(connection, |connection| {
        let (snapshot, watermark) = resolve_snapshot(connection, None)?;
        let mut inventory = EvalInventory {
            source_ids: query.source_ids.clone(),
            trace_evidence_snapshot: snapshot,
            evaluation_metadata: EvaluationMetadata::Current,
            outcomes: Vec::new(),
        };
        inventory.source_ids.sort_unstable();
        if !table_exists(connection, "agenturm_eval_outcomes")? {
            return Ok(inventory);
        }
        let mut next_key = connection.prepare(
            "SELECT trace_id FROM agenturm_eval_outcomes
             WHERE trace_source_id=?1 AND trace_id>?2 ORDER BY trace_id LIMIT 1",
        )?;
        let mut latest = connection.prepare(
            "SELECT revision, outcome_json FROM agenturm_eval_outcomes
             WHERE trace_source_id=?1 AND trace_id=?2 ORDER BY revision DESC LIMIT 1",
        )?;
        let budget_error = || StoreError::EvalInventoryTooLarge {
            max_trace_keys: MAX_EVAL_INVENTORY_TRACE_KEYS,
            max_row_bytes: MAX_EVAL_INVENTORY_ROW_BYTES,
        };
        let mut trace_keys = 0usize;
        let mut row_bytes = 0usize;
        for source in &inventory.source_ids {
            let source_key = lookup_source_key(connection, source.as_str())?;
            let mut after = String::new();
            while let Some(trace_id) = next_key
                .query_row(params![source.as_str(), after], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?
            {
                if trace_keys == MAX_EVAL_INVENTORY_TRACE_KEYS {
                    return Err(budget_error());
                }
                trace_keys += 1;
                let (revision, content): (i64, Option<String>) = latest
                    .query_row(params![source.as_str(), trace_id], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })?;
                after = trace_id;
                let Some(content) = content else {
                    continue;
                };
                if !retained_trace(connection, source_key, &after, Some(watermark))? {
                    continue;
                }
                let outcome = decode_outcome(&content, &after)?;
                let revision = u64::try_from(revision)
                    .map_err(|_| StoreError::Invalid("stored evaluation metadata is invalid"))?;
                let row = EvalInventoryRow {
                    trace_source_id: source.clone(),
                    revision,
                    outcome,
                };
                row_bytes +=
                    serde_json::to_vec(&row)?.len() + usize::from(!inventory.outcomes.is_empty());
                if row_bytes > MAX_EVAL_INVENTORY_ROW_BYTES {
                    return Err(budget_error());
                }
                inventory.outcomes.push(row);
            }
        }
        Ok(inventory)
    })
}

pub(super) fn query_selected_eval_outcomes(
    connection: &Connection,
    source: &ExtensionId,
    query: &SelectedEvalQuery,
) -> Result<Option<SelectedEvalPage>> {
    if !source.as_str().starts_with("otlp.")
        || !valid_trace_id(&query.trace_id)
        || matches!(&query.view, EvalQuery::History { trace_id, .. } if trace_id != &query.trace_id)
    {
        return Err(StoreError::Invalid("invalid selected evaluation trace"));
    }
    with_read_fence(connection, |connection| {
        let (_, watermark) = resolve_snapshot(connection, Some(query.evidence_snapshot))?;
        let source_key = lookup_source_key(connection, source.as_str())?;
        if !retained_trace(connection, source_key, &query.trace_id, Some(watermark))? {
            return Ok(None);
        }
        let page = query_eval_outcomes_in(connection, source, &query.view)?;
        let current_revision = if !table_exists(connection, "agenturm_eval_outcomes")? {
            None
        } else {
            connection
                .query_row(
                    "SELECT MAX(revision) FROM agenturm_eval_outcomes
                     WHERE trace_source_id = ?1 AND trace_id = ?2 AND outcome_json IS NOT NULL",
                    params![source.as_str(), query.trace_id],
                    |row| row.get::<_, Option<i64>>(0),
                )?
                .map(|revision| {
                    u64::try_from(revision)
                        .map_err(|_| StoreError::Invalid("stored evaluation metadata is invalid"))
                })
                .transpose()?
        };
        Ok(Some(SelectedEvalPage {
            current_revision,
            page,
        }))
    })
}

pub(super) fn eval_outcome(
    connection: &Connection,
    source: &ExtensionId,
    trace_id: &str,
) -> Result<Option<RetainedEvalOutcome>> {
    if !source.as_str().starts_with("otlp.") || !valid_trace_id(trace_id) {
        return Err(StoreError::Invalid("invalid evaluation trace source or ID"));
    }
    with_read_fence(connection, |connection| {
        if !table_exists(connection, "agenturm_eval_outcomes")? {
            return Ok(None);
        }
        let source_key = lookup_source_key(connection, source.as_str())?;
        if !retained_trace(connection, source_key, trace_id, None)? {
            return Ok(None);
        }
        let (detail_flag, snapshot) = detail_metadata(connection)?;
        let row: Option<(i64, Option<String>, Option<String>)> = connection
            .query_row(
                &format!(
                    "SELECT e.revision, e.outcome_json, {detail_flag}
                     FROM agenturm_eval_outcomes e
                     WHERE e.trace_source_id = ?1 AND e.trace_id = ?2
                     ORDER BY e.revision DESC LIMIT 1"
                ),
                params![source.as_str(), trace_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((revision, Some(content), receipt_id)) = row else {
            return Ok(None);
        };
        let outcome = decode_outcome(&content, trace_id)?;
        let revision = u64::try_from(revision)
            .map_err(|_| StoreError::Invalid("stored evaluation metadata is invalid"))?;
        Ok(Some(RetainedEvalOutcome {
            trace_source_id: source.clone(),
            revision,
            detail_selection: detail_selection(snapshot, receipt_id, source, trace_id, revision),
            outcome,
        }))
    })
}

struct CompactTraceSupport {
    event_id: String,
    revision: u32,
    request_id: String,
}

fn compact_trace_support(
    connection: &Connection,
    source: &ExtensionId,
    trace: &str,
) -> Result<CompactTraceSupport> {
    let row: Option<(String, i64, String)> = connection
        .query_row(
            "SELECT o.event_id, o.revision, b.request_id
             FROM agenturm_observations AS o
             JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
             JOIN agenturm_history_batches AS b ON b.sequence = o.history_sequence
             WHERE s.source_id = ?1 AND o.scope = 'session'
               AND o.kind_code = 26
               AND json_extract(o.kind_json, '$.kind') = 'trace_span'
               AND json_extract(o.kind_json, '$.trace_id') = ?2
             ORDER BY o.history_sequence DESC, o.event_id, o.revision DESC LIMIT 1",
            params![source.as_str().as_bytes(), trace],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((event_id, revision, request_id)) = row else {
        return Err(StoreError::EvalTraceNotRetained);
    };
    Ok(CompactTraceSupport {
        event_id,
        revision: u32::try_from(revision)
            .map_err(|_| StoreError::Invalid("stored revision is invalid"))?,
        request_id,
    })
}

pub(super) fn import_eval_outcomes(
    connection: &mut Connection,
    source: &ExtensionId,
    outcomes: &[EvalOutcome],
) -> Result<EvalImportReport> {
    import_eval_outcomes_with_details(connection, source, outcomes, &[])
}

pub(super) fn import_eval_outcomes_with_details(
    connection: &mut Connection,
    source: &ExtensionId,
    outcomes: &[EvalOutcome],
    details: &[EvalDetailRecord],
) -> Result<EvalImportReport> {
    if !source.as_str().starts_with("otlp.") || outcomes.len() > MAX_EVAL_OUTCOMES {
        return Err(StoreError::Invalid(
            "evaluation import requires a bounded batch and an OTLP source",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for outcome in outcomes {
        outcome.validate()?;
        if !seen.insert(outcome.trace_id.as_str()) {
            return Err(StoreError::Invalid(
                "duplicate trace ID in evaluation import",
            ));
        }
    }
    let details_map: BTreeMap<&str, crate::eval_detail::EncodedDetail> = if details.is_empty() {
        BTreeMap::new()
    } else {
        if !table_exists(connection, "agenturm_eval_details")?
            || !table_exists(connection, "agenturm_eval_detail_admissions")?
            || !table_exists(connection, "agenturm_eval_outcomes")?
        {
            return Err(StoreError::Invalid(
                "evaluation detail requires a private leased history",
            ));
        }
        crate::eval_detail::encode_batch(outcomes, details)?
    };
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut report = EvalImportReport::default();
    let mut admission: Option<i64> = None;
    for outcome in outcomes {
        let detail = details_map.get(outcome.trace_id.as_str());
        let support = if detail.is_some() {
            Some(compact_trace_support(
                &transaction,
                source,
                &outcome.trace_id,
            )?)
        } else {
            let source_key = lookup_source_key(&transaction, source.as_str())?;
            if !retained_trace(&transaction, source_key, &outcome.trace_id, None)? {
                return Err(StoreError::EvalTraceNotRetained);
            }
            None
        };
        let content = serde_json::to_string(outcome)?;
        let digest: [u8; 32] = Sha256::digest(content.as_bytes()).into();
        let (prior, replay): (Option<i64>, Option<i64>) = transaction.query_row(
            "SELECT (SELECT max(revision) FROM agenturm_eval_outcomes
                       WHERE trace_source_id=?1 AND trace_id=?2),
                    (SELECT revision FROM agenturm_eval_outcomes
                       WHERE trace_source_id=?1 AND trace_id=?2 AND outcome_digest=?3)",
            params![source.as_str(), outcome.trace_id, digest],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if let Some(revision) = replay {
            if let Some(detail) = detail {
                let matching: bool = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agenturm_eval_details
                        WHERE trace_source_id=?1 AND trace_id=?2 AND revision=?3 AND detail_digest=?4)",
                    params![source.as_str(), outcome.trace_id, revision, detail.digest],
                    |row| row.get(0),
                )?;
                if !matching {
                    return Err(StoreError::Invalid(
                        "evaluation detail differs from its original import",
                    ));
                }
            }
            report.replayed += 1;
            continue;
        }
        let revision = prior
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(StoreError::Invalid("evaluation revision is exhausted"))?;
        transaction.execute(
            "INSERT INTO agenturm_eval_outcomes
                (trace_source_id,trace_id,revision,outcome_digest,outcome_json)
             VALUES (?1,?2,?3,?4,?5)",
            params![source.as_str(), outcome.trace_id, revision, digest, content],
        )?;
        if let (Some(detail), Some(support)) = (detail, support) {
            let sequence = match admission {
                Some(sequence) => sequence,
                None => {
                    let history_sequence = v2_admission::allocate_history_sequence(&transaction)
                        .map_err(super::map_admission_error)?;
                    let sequence = history_sequence.get();
                    let mut hash = Sha256::new();
                    hash.update(b"agenturm-eval-detail-admission/1\0");
                    hash.update(source.as_str());
                    hash.update(b"\0");
                    for (trace, item) in &details_map {
                        hash.update(trace.as_bytes());
                        hash.update(item.digest);
                    }
                    let batch_digest: [u8; 32] = hash.finalize().into();
                    transaction.execute(
                        "INSERT INTO agenturm_eval_detail_admissions
                            (sequence,trace_source_id,batch_digest,receipt_id)
                         VALUES (?1,?2,?3,lower(hex(randomblob(16))))",
                        params![sequence, source.as_str(), batch_digest],
                    )?;
                    admission = Some(sequence);
                    sequence
                }
            };
            transaction.execute(
                "INSERT INTO agenturm_eval_details
                    (trace_source_id,trace_id,revision,admitted_sequence,
                     support_event_id,support_revision,support_request_id,
                     detail_digest,detail_json)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    source.as_str(),
                    outcome.trace_id,
                    revision,
                    sequence,
                    support.event_id,
                    i64::from(support.revision),
                    support.request_id,
                    detail.digest,
                    detail.json
                ],
            )?;
        }
        if prior.is_some() {
            report.corrected += 1;
        } else {
            report.inserted += 1;
        }
    }
    transaction.commit()?;
    Ok(report)
}

pub(super) fn with_eval_result_detail<T>(
    connection: &Connection,
    selected: &EvalDetailSelection,
    finding: Option<&EvalFindingSelection>,
    consume: impl FnOnce(&EvalResultDetail) -> T,
) -> Result<Option<T>> {
    if !table_exists(connection, "agenturm_eval_details")?
        || !table_exists(connection, "agenturm_eval_detail_admissions")?
        || !table_exists(connection, "agenturm_eval_outcomes")?
    {
        return Err(StoreError::Invalid(
            "evaluation detail requires a private leased history",
        ));
    }
    let scope = eval_detail_grant_scope(&selected.trace_source_id)?;
    if !valid_trace_id(&selected.trace_id)
        || !(1..=i64::MAX as u64).contains(&selected.revision)
        || selected.receipt_id.len() != 32
        || !selected
            .receipt_id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(StoreError::Invalid("invalid evaluation detail occurrence"));
    }
    with_read_fence(connection, |connection| {
        if !grant_currently_enabled(connection, &scope)? {
            return Err(StoreError::StaleContentGrant);
        }
        let (_, watermark) = resolve_snapshot(connection, Some(selected.snapshot_id))?;
        let evidence_watermark = if let Some(finding) = finding {
            if history_identity(connection)? != finding.history_identity {
                return Err(StoreError::SnapshotReplaced);
            }
            let (_, evidence) = resolve_snapshot(connection, Some(finding.evidence_snapshot))?;
            if evidence > watermark {
                return Err(StoreError::Invalid(
                    "evaluation detail predates its trace evidence selection",
                ));
            }
            Some(evidence)
        } else {
            None
        };
        let row: Option<(String, [u8; 32], i64)> = connection
            .query_row(
                "SELECT d.detail_json, d.detail_digest, json_array_length(e.outcome_json, '$.scores')
                 FROM agenturm_eval_details AS d
                 JOIN agenturm_eval_detail_admissions AS admission
                   ON admission.sequence = d.admitted_sequence AND admission.trace_source_id = d.trace_source_id
                 JOIN agenturm_eval_outcomes AS e USING(trace_source_id, trace_id, revision)
                 JOIN agenturm_v2_source_keys AS s ON s.source_id = CAST(d.trace_source_id AS BLOB)
                 JOIN agenturm_observations AS o
                   ON o.source_key = s.source_key AND o.event_id = d.support_event_id
                  AND o.revision = d.support_revision
                 JOIN agenturm_history_batches AS support
                   ON support.sequence = o.history_sequence AND support.request_id = d.support_request_id
                 WHERE d.trace_source_id = ?1 AND d.trace_id = ?2 AND d.revision = ?3
                   AND d.detail_json IS NOT NULL AND e.outcome_json IS NOT NULL
                   AND admission.sequence <= ?4 AND support.sequence <= ?4
                   AND admission.receipt_id = ?5
                   AND o.scope = 'session' AND o.kind_code = 26
                   AND json_extract(o.kind_json, '$.kind') = 'trace_span'
                   AND json_extract(o.kind_json, '$.trace_id') = d.trace_id
                   AND (?6 IS NULL OR (
                       json_extract(e.outcome_json, '$.passed') = 0
                       AND NOT EXISTS (
                           SELECT 1 FROM agenturm_eval_outcomes AS latest
                           WHERE latest.trace_source_id = e.trace_source_id
                             AND latest.trace_id = e.trace_id
                             AND latest.revision > e.revision)
                       AND EXISTS (
                           SELECT 1 FROM agenturm_observations AS trace
                           JOIN agenturm_history_batches AS batch
                             ON batch.sequence = trace.history_sequence
                           WHERE trace.source_key = s.source_key AND trace.scope = 'session'
                             AND trace.kind_code = 26
                             AND json_extract(trace.kind_json, '$.kind') = 'trace_span'
                             AND json_extract(trace.kind_json, '$.trace_id') = e.trace_id
                             AND batch.sequence <= ?6)))",
                params![
                    selected.trace_source_id.as_str(),
                    selected.trace_id,
                    selected.revision as i64,
                    watermark,
                    selected.receipt_id,
                    evidence_watermark
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((json, digest, score_count)) = row else {
            return Ok(None);
        };
        let score_count = usize::try_from(score_count)
            .map_err(|_| StoreError::Invalid("retained evaluation detail is invalid"))?;
        let mut hash = Sha256::new();
        hash.update(b"agenturm-eval-detail-text/1\0");
        hash.update(json.as_bytes());
        let actual: [u8; 32] = hash.finalize().into();
        if actual != digest {
            return Err(StoreError::Invalid("retained evaluation detail is invalid"));
        }
        let detail: EvalResultDetail = serde_json::from_str(&json)
            .map_err(|_| StoreError::Invalid("retained evaluation detail is invalid"))?;
        if detail
            .scores
            .iter()
            .any(|row| row.score_index >= score_count)
            || detail
                .scores
                .windows(2)
                .any(|rows| rows[0].score_index >= rows[1].score_index)
        {
            return Err(StoreError::Invalid(
                "evaluation detail has invalid score positions",
            ));
        }
        detail.validate()?;
        Ok(Some(consume(&detail)))
    })
}

fn grant_currently_enabled(connection: &Connection, scope: &ContentGrantScope) -> Result<bool> {
    if !table_exists(connection, "agenturm_content_grants")? {
        return Ok(false);
    }
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agenturm_content_grants
            WHERE source_id = ?1 AND kind = ?2 AND source_fingerprint = ?3 AND enabled = 1)",
        params![
            scope.source_id().as_str(),
            kind_str(scope.kind()),
            scope.source_fingerprint()
        ],
        |row| row.get(0),
    )?)
}

pub(super) fn grant_content(
    connection: &Connection,
    scope: &ContentGrantScope,
) -> Result<ProjectionContentGrant> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let (epoch, nonce): (i64, Vec<u8>) = transaction.query_row(
        "INSERT INTO agenturm_content_grants
            (source_id, kind, source_fingerprint, epoch, nonce, enabled)
         VALUES (?1, ?2, ?3, 1, randomblob(16), 1)
         ON CONFLICT(source_id, kind) DO UPDATE SET
            source_fingerprint = excluded.source_fingerprint,
            epoch = CASE WHEN source_fingerprint = excluded.source_fingerprint AND enabled = 1
                     THEN epoch ELSE epoch + 1 END,
            nonce = CASE WHEN source_fingerprint = excluded.source_fingerprint AND enabled = 1
                     THEN nonce ELSE excluded.nonce END,
            enabled = 1
         RETURNING epoch, nonce",
        params![
            scope.source_id().as_str(),
            kind_str(scope.kind()),
            scope.source_fingerprint()
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let nonce: [u8; 16] = nonce
        .try_into()
        .map_err(|_| StoreError::Invalid("stored content grant nonce is invalid"))?;
    transaction.commit()?;
    Ok(ProjectionContentGrant {
        scope: scope.clone(),
        epoch,
        nonce,
    })
}

pub(super) fn grant_metadata(
    connection: &Connection,
    scope: &MetadataGrantScope,
) -> Result<MetadataGrant> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let (epoch, nonce): (i64, Vec<u8>) = transaction.query_row(
        "INSERT INTO agenturm_content_grants
            (source_id, kind, source_fingerprint, epoch, nonce, enabled)
         VALUES (?1, ?2, ?3, 1, randomblob(16), 1)
         ON CONFLICT(source_id, kind) DO UPDATE SET
            source_fingerprint = excluded.source_fingerprint,
            epoch = CASE WHEN source_fingerprint = excluded.source_fingerprint AND enabled = 1
                     THEN epoch ELSE epoch + 1 END,
            nonce = CASE WHEN source_fingerprint = excluded.source_fingerprint AND enabled = 1
                     THEN nonce ELSE excluded.nonce END,
            enabled = 1
         RETURNING epoch, nonce",
        params![
            scope.source_id().as_str(),
            scope.kind().as_str(),
            scope.source_fingerprint()
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let nonce: [u8; 16] = nonce
        .try_into()
        .map_err(|_| StoreError::Invalid("stored metadata grant nonce is invalid"))?;
    transaction.commit()?;
    Ok(MetadataGrant::from_parts(scope.clone(), epoch, nonce))
}

pub(super) fn revoke_content(
    connection: &Connection,
    source_id: &ExtensionId,
    kind: ContentKind,
) -> Result<bool> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let changed = transaction.execute(
        "UPDATE agenturm_content_grants SET enabled = 0
         WHERE source_id = ?1 AND kind = ?2 AND enabled = 1",
        params![source_id.as_str(), kind_str(kind)],
    )?;
    transaction.commit()?;
    Ok(changed != 0)
}

pub(super) fn revoke_bound_metadata(
    connection: &Connection,
    scope: &MetadataGrantScope,
) -> Result<bool> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let changed = transaction.execute(
        "UPDATE agenturm_content_grants SET enabled = 0
         WHERE source_id = ?1 AND kind = ?2 AND source_fingerprint = ?3 AND enabled = 1",
        params![
            scope.source_id().as_str(),
            scope.kind().as_str(),
            scope.source_fingerprint()
        ],
    )?;
    transaction.commit()?;
    Ok(changed != 0)
}

pub(super) fn revoke_bound_content(
    connection: &Connection,
    scope: &ContentGrantScope,
) -> Result<bool> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let changed = transaction.execute(
        "UPDATE agenturm_content_grants SET enabled = 0
         WHERE source_id = ?1 AND kind = ?2 AND source_fingerprint = ?3 AND enabled = 1",
        params![
            scope.source_id().as_str(),
            kind_str(scope.kind()),
            scope.source_fingerprint()
        ],
    )?;
    transaction.commit()?;
    Ok(changed != 0)
}

pub(super) fn revoke_source_content(
    connection: &Connection,
    source_id: &ExtensionId,
) -> Result<bool> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let changed = transaction.execute(
        "UPDATE agenturm_content_grants SET enabled = 0
         WHERE source_id = ?1 AND enabled = 1",
        [source_id.as_str()],
    )?;
    transaction.commit()?;
    Ok(changed != 0)
}

pub(super) fn current_content_grant(
    connection: &Connection,
    scope: &ContentGrantScope,
) -> Result<Option<ProjectionContentGrant>> {
    if !table_exists(connection, "agenturm_content_grants")? {
        return Ok(None);
    }
    let row: Option<(i64, Vec<u8>)> = connection
        .query_row(
            "SELECT epoch, nonce FROM agenturm_content_grants
             WHERE source_id = ?1 AND kind = ?2 AND source_fingerprint = ?3 AND enabled = 1",
            params![
                scope.source_id().as_str(),
                kind_str(scope.kind()),
                scope.source_fingerprint()
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(epoch, nonce)| {
        let nonce: [u8; 16] = nonce
            .try_into()
            .map_err(|_| StoreError::Invalid("stored content grant nonce is invalid"))?;
        Ok(ProjectionContentGrant {
            scope: scope.clone(),
            epoch,
            nonce,
        })
    })
    .transpose()
}

pub(super) fn verify_content_grant(
    connection: &Connection,
    scope: &ContentGrantScope,
    grant: &ProjectionContentGrant,
) -> Result<()> {
    if scope != grant.scope() {
        return Err(StoreError::StaleContentGrant);
    }
    let Some(current) = current_content_grant(connection, scope)? else {
        return Err(StoreError::StaleContentGrant);
    };
    if current.scope != grant.scope || current.epoch != grant.epoch || current.nonce != grant.nonce
    {
        return Err(StoreError::StaleContentGrant);
    }
    Ok(())
}

pub(super) fn current_user_text_evidence(
    connection: &Connection,
    scope: &ContentGrantScope,
    event_id: &str,
    revision: u32,
    worker_id: Option<&str>,
) -> Result<Option<UserTextEvidence>> {
    let mut found = current_user_text_candidates(
        connection,
        scope,
        Some(event_id),
        None,
        worker_id,
        Some(revision),
    )?;
    Ok(found.pop().map(|(_, evidence)| evidence))
}

pub(super) fn current_user_text_references(
    connection: &Connection,
    scope: &ContentGrantScope,
    session_id: &str,
    worker_id: Option<&str>,
) -> Result<Vec<(String, UserTextEvidence)>> {
    current_user_text_candidates(connection, scope, None, Some(session_id), worker_id, None)
}

fn current_user_text_candidates(
    connection: &Connection,
    scope: &ContentGrantScope,
    event_id: Option<&str>,
    session_id: Option<&str>,
    worker_id: Option<&str>,
    revision: Option<u32>,
) -> Result<Vec<(String, UserTextEvidence)>> {
    if !matches!(
        scope.kind(),
        ContentKind::PiUserText
            | ContentKind::CodexUserText
            | ContentKind::ClaudeUserText
            | ContentKind::KiroUserText
            | ContentKind::OpenCodeUserText
    ) {
        return Err(StoreError::StaleContentGrant);
    }
    let opencode = scope.kind() == ContentKind::OpenCodeUserText;
    with_read_fence(connection, |connection| {
        let (snapshot_id, watermark) = resolve_snapshot(connection, None)?;
        let Some(source_key) = lookup_source_key(connection, scope.source_id().as_str())? else {
            return Ok(Vec::new());
        };
        let limit = i64::try_from(MAX_PROMPT_REFERENCES)
            .map_err(|_| StoreError::Invalid("prompt reference limit is invalid"))?;
        let mut statement = connection.prepare(
            "SELECT o.event_id, state.cursor, ss.session_id, o.worker_id, o.turn_id,
                    o.observed_at_unix_ns, o.revision, proof.cursor
             FROM agenturm_observations AS o
             JOIN agenturm_source_state AS state ON state.source_id = :source_text
             JOIN agenturm_history_batches AS admission ON admission.sequence = o.history_sequence
             LEFT JOIN agenturm_v2_session_keys AS ss
               ON ss.session_key = o.session_key AND ss.source_key = o.source_key
             LEFT JOIN agenturm_history_batches AS proof_batch
               ON proof_batch.sequence = o.history_sequence
             LEFT JOIN agenturm_content_cursor_proofs AS proof
               ON proof.request_id = proof_batch.request_id
              AND ((:opencode AND proof.cursor GLOB 'oc4:*')
                   OR (NOT :opencode AND proof.cursor GLOB 'v2:*'))
             WHERE o.source_key = :source_key
               AND (:event_id IS NULL OR o.event_id = :event_id)
               AND (:revision IS NULL OR o.revision = :revision)
               AND (:session_blob IS NULL OR ss.session_id = :session_blob
                    OR (:worker_blob IS NOT NULL AND ss.session_id = :worker_blob))
               AND ((:worker IS NULL AND o.worker_id IS NULL) OR o.worker_id = :worker)
               AND o.scope = 'session' AND o.turn_id IS NOT NULL AND o.operation_id IS NULL
               AND o.kind_code = 11
               AND json_extract(o.kind_json, '$.kind') = 'message'
               AND json_extract(o.kind_json, '$.role') = 'user'
               AND o.history_sequence <= :watermark
               AND (proof.request_id IS NOT NULL
                    OR ((NOT :opencode OR state.cursor GLOB 'oc3:*')
                        AND o.history_sequence = (
                            SELECT newest.sequence FROM agenturm_history_batches AS newest
                            JOIN agenturm_ingest_receipts AS receipt USING(request_id)
                            WHERE receipt.source_id = :source_text
                            ORDER BY newest.sequence DESC LIMIT 1)))
               AND NOT EXISTS (
                   SELECT 1 FROM agenturm_observations AS newer
                   WHERE newer.source_key = o.source_key AND newer.event_id = o.event_id
                         AND newer.revision > o.revision
                         AND NOT (:opencode AND :event_id IS NOT NULL AND proof.request_id IS NOT NULL)
                   UNION ALL
                   SELECT 1 FROM agenturm_retired_observations AS newer
                   WHERE newer.source_id = :source_text AND newer.event_id = o.event_id
                         AND newer.revision > o.revision
               )
             ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC
             LIMIT :limit",
        )?;
        let source_text = scope.source_id().as_str();
        let session_bytes = session_id.map(str::as_bytes);
        let worker_bytes = worker_id.map(str::as_bytes);
        let rows = statement.query_map(
            rusqlite::named_params! {
                ":source_text": source_text,
                ":source_key": source_key,
                ":event_id": event_id,
                ":revision": revision.map(i64::from),
                ":session_blob": session_bytes,
                ":worker_blob": worker_bytes,
                ":worker": worker_id,
                ":opencode": opencode,
                ":watermark": watermark,
                ":limit": limit,
            },
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<Vec<u8>>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            },
        )?;
        let mut found = Vec::new();
        for row in rows {
            let (
                event_id,
                cursor,
                session_bytes,
                worker_id,
                turn_id,
                observed_at,
                revision,
                admitted_cursor,
            ) = row?;
            let session_bytes = session_bytes.ok_or(StoreError::Invalid(
                "stored user message is missing its session identity",
            ))?;
            let session_id = decode_stored_session(session_bytes)?;
            let observed_at_unix_ns = u64::try_from(observed_at)
                .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
            let revision = u32::try_from(revision)
                .map_err(|_| StoreError::Invalid("stored revision is invalid"))?;
            found.push((
                event_id,
                UserTextEvidence {
                    cursor,
                    admitted_cursor,
                    session_id,
                    worker_id,
                    turn_id,
                    observed_at_unix_ns,
                    revision,
                    snapshot_id,
                },
            ));
        }
        found.reverse();
        Ok(found)
    })
}

pub(super) fn current_codex_operation_evidence(
    connection: &Connection,
    scope: &ContentGrantScope,
    grant: &ProjectionContentGrant,
    selection: &CodexOperationSelection<'_>,
) -> Result<Option<CodexOperationEvidence>> {
    let observation_kind = match scope.kind() {
        ContentKind::CodexMcpPayload | ContentKind::ClaudeMcpPayload => "mcp_call",
        ContentKind::CodexEditDetail | ContentKind::ClaudeEditDetail
            if selection.turn_id.is_some() =>
        {
            "file_edit"
        }
        ContentKind::PiEditDetail | ContentKind::OpenCodeEditDetail
            if selection.turn_id.is_some() =>
        {
            "file_change"
        }
        ContentKind::PiMcpDetail | ContentKind::CodexCommandDetail
            if selection.turn_id.is_some() =>
        {
            "tool"
        }
        _ => return Err(StoreError::StaleContentGrant),
    };
    verify_content_grant(connection, scope, grant)?;
    let Some(source_key) = lookup_source_key(connection, scope.source_id().as_str())? else {
        return Ok(None);
    };
    let source_text = scope.source_id().as_str();
    let opencode = matches!(scope.kind(), ContentKind::OpenCodeEditDetail);
    let pi_mcp = matches!(scope.kind(), ContentKind::PiMcpDetail);
    let mut statement = connection.prepare(
        "SELECT state.cursor, COALESCE(proof.cursor, state.cursor), o.turn_id,
                o.observed_at_unix_ns, json_extract(o.kind_json, '$.digest'),
                CASE WHEN json_extract(o.kind_json, '$.files') BETWEEN 1 AND 65535
                     THEN json_extract(o.kind_json, '$.files') END
         FROM agenturm_observations AS o
         JOIN agenturm_source_state AS state ON state.source_id = :source_text
         JOIN agenturm_history_batches AS batch ON batch.sequence = o.history_sequence
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         LEFT JOIN agenturm_content_cursor_proofs AS proof
           ON proof.request_id = batch.request_id
         WHERE o.source_key = :source_key AND o.event_id = :event AND o.revision = :revision
           AND o.session_key IS NOT NULL AND ss.session_id = :session
           AND o.operation_id = :operation
           AND o.scope = 'session'
           AND ((:worker IS NULL AND o.worker_id IS NULL) OR o.worker_id = :worker)
           AND o.turn_id IS NOT NULL AND (:turn IS NULL OR o.turn_id = :turn)
           AND ((:opencode AND (state.cursor GLOB 'oc5:*' OR state.cursor GLOB 'oc6:*:p:*'))
                OR (NOT :opencode AND (
                    proof.cursor GLOB 'v2:*'
                    OR (state.cursor GLOB 'v2:*' AND o.history_sequence = (
                        SELECT newest.sequence FROM agenturm_history_batches AS newest
                        JOIN agenturm_ingest_receipts AS receipt USING(request_id)
                        WHERE receipt.source_id = :source_text
                        ORDER BY newest.sequence DESC LIMIT 1)))))
           AND json_extract(o.kind_json, '$.kind') = :kind
           AND (:kind <> 'tool' OR json_extract(o.kind_json, '$.category') =
                CASE WHEN :pi_mcp THEN 'mcp' ELSE 'shell' END)
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_observations AS newer
               WHERE newer.source_key = o.source_key AND newer.event_id = o.event_id
                     AND newer.revision > o.revision
               UNION ALL
               SELECT 1 FROM agenturm_retired_observations AS newer
               WHERE newer.source_id = :source_text AND newer.event_id = o.event_id
                     AND newer.revision > o.revision
           )",
    )?;
    let row: Option<RawCodexEvidenceRow> = statement
        .query_row(
            rusqlite::named_params! {
                ":source_text": source_text,
                ":source_key": source_key,
                ":event": selection.event_id,
                ":revision": i64::from(selection.revision),
                ":session": selection.session_id.as_bytes(),
                ":operation": selection.operation_id,
                ":worker": selection.worker_id,
                ":turn": selection.turn_id,
                ":opencode": opencode,
                ":kind": observation_kind,
                ":pi_mcp": pi_mcp,
            },
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((cursor, admitted_cursor, turn_id, observed_at, digest, files)) = row else {
        return Ok(None);
    };
    let observed_at_unix_ns = u64::try_from(observed_at)
        .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
    let files = files
        .map(|files| {
            u16::try_from(files).map_err(|_| StoreError::Invalid("stored file count is invalid"))
        })
        .transpose()?;
    Ok(Some(CodexOperationEvidence {
        cursor,
        admitted_cursor,
        turn_id,
        observed_at_unix_ns,
        digest,
        files,
    }))
}
