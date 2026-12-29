//! Structural evaluation results bound to exact retained trace identities.

use super::*;
use serde::de::{IgnoredAny, SeqAccess, Visitor};
use serde_json::Number;

pub const MAX_EVAL_OUTCOMES: usize = 1_024;
pub(super) const MAX_EVAL_SCORES: usize = 32;
const MAX_METADATA_LABEL_BYTES: usize = 128;

const TRACE_LOOKUP_INDEX: &str = "CREATE INDEX agenturm_observations_by_trace
    ON agenturm_observations (source_id, json_extract(kind_json,'$.trace_id'))
    WHERE scope='session' AND json_extract(kind_json,'$.kind')='trace_span'";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalScore {
    pub scorer: String,
    pub passed: Option<bool>,
    pub score: Option<Number>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalOutcome {
    pub trace_id: String,
    pub passed: bool,
    pub task_id: Option<String>,
    pub provider_model: Option<String>,
    #[serde(deserialize_with = "deserialize_eval_scores")]
    pub scores: Vec<EvalScore>,
}

/// Bounds allocation when decoding a batch through the native broker wire.
pub fn deserialize_eval_batch<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<T>, D::Error> {
    deserialize_capped::<D, T, MAX_EVAL_OUTCOMES>(deserializer)
}

pub(super) fn deserialize_eval_scores<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<T>, D::Error> {
    deserialize_capped::<D, T, MAX_EVAL_SCORES>(deserializer)
}

pub(super) fn deserialize_capped<
    'de,
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
    const LIMIT: usize,
>(
    deserializer: D,
) -> std::result::Result<Vec<T>, D::Error> {
    struct Capped<T, const LIMIT: usize>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>, const LIMIT: usize> Visitor<'de> for Capped<T, LIMIT> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
            write!(
                formatter,
                "an evaluation array with at most {LIMIT} entries"
            )
        }

        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> std::result::Result<Vec<T>, A::Error> {
            let mut values =
                Vec::with_capacity(sequence.size_hint().unwrap_or_default().min(LIMIT));
            while values.len() < LIMIT {
                let Some(value) = sequence.next_element()? else {
                    return Ok(values);
                };
                values.push(value);
            }
            if sequence.next_element::<IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::invalid_length(LIMIT + 1, &self));
            }
            Ok(values)
        }
    }

    deserializer.deserialize_seq(Capped::<T, LIMIT>(std::marker::PhantomData))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalImportReport {
    pub inserted: usize,
    pub corrected: usize,
    pub replayed: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedEvalOutcome {
    pub trace_source_id: ExtensionId,
    pub revision: u64,
    pub outcome: EvalOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_selection: Option<EvalDetailSelection>,
}

/// Bounded current-state metadata browsing. Each call reads one SQLite snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "view", rename_all = "snake_case", deny_unknown_fields)]
pub enum EvalQuery {
    Latest {
        after_trace_id: Option<String>,
        limit: usize,
    },
    History {
        trace_id: String,
        before_revision: Option<u64>,
        limit: usize,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalPage {
    pub outcomes: Vec<RetainedEvalOutcome>,
    pub next_trace_id: Option<String>,
    pub next_before_revision: Option<u64>,
}

/// Reads current evaluation metadata for a trace selected in durable history.
/// The snapshot identifies the trace evidence and its branch. Evaluation
/// revisions themselves are read from the database's current retained state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedEvalQuery {
    pub trace_id: String,
    pub evidence_snapshot: ReadSnapshot,
    pub view: EvalQuery,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedEvalPage {
    pub current_revision: Option<u64>,
    pub page: EvalPage,
}

impl EvalOutcome {
    pub fn validate(&self) -> Result<()> {
        if !valid_trace_id(&self.trace_id)
            || self.task_id.as_deref().is_some_and(|id| !valid_label(id))
            || self
                .provider_model
                .as_deref()
                .is_some_and(|id| !valid_label(id))
            || self.scores.len() > MAX_EVAL_SCORES
            || self.scores.iter().any(|score| {
                !valid_label(&score.scorer) || (score.passed.is_none() && score.score.is_none())
            })
        {
            return Err(StoreError::Invalid(
                "invalid evaluation trace ID, metadata label, or score",
            ));
        }
        Ok(())
    }
}

impl Store {
    /// Import one batch of safe evaluation metadata. Only exact retained traces
    /// in the selected source are eligible. Failed joins leave the batch unchanged.
    pub fn import_eval_outcomes(
        &mut self,
        source: &ExtensionId,
        outcomes: &[EvalOutcome],
    ) -> Result<EvalImportReport> {
        self.import_eval_outcomes_with_details(source, outcomes, &[])
    }

    pub fn import_eval_outcomes_with_details(
        &mut self,
        source: &ExtensionId,
        outcomes: &[EvalOutcome],
        details: &[EvalDetailRecord],
    ) -> Result<EvalImportReport> {
        if !source.as_str().starts_with("otlp.") || outcomes.len() > MAX_EVAL_OUTCOMES {
            return Err(StoreError::Invalid(
                "evaluation import requires a bounded batch and an OTLP source",
            ));
        }
        let mut seen = BTreeSet::new();
        for outcome in outcomes {
            outcome.validate()?;
            if !seen.insert(outcome.trace_id.as_str()) {
                return Err(StoreError::Invalid(
                    "duplicate trace ID in evaluation import",
                ));
            }
        }
        self.verify_write_admission()?;
        let details = if details.is_empty() {
            BTreeMap::new()
        } else {
            self.require_eval_detail_storage()?;
            eval_detail::encode_batch(outcomes, details)?
        };
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut report = EvalImportReport::default();
        let mut admission = None;
        for outcome in outcomes {
            let detail = details.get(outcome.trace_id.as_str());
            let support = if detail.is_some() {
                Some(eval_detail::trace_support(
                    &transaction,
                    source,
                    &outcome.trace_id,
                )?)
            } else {
                if !retained_trace(&transaction, source, &outcome.trace_id)? {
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
                    detail.verify_replay(&transaction, source, &outcome.trace_id, revision)?;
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
                        let sequence = eval_detail::admit_marker(&transaction, source, &details)?;
                        admission = Some(sequence);
                        sequence
                    }
                };
                detail.insert(
                    &transaction,
                    source,
                    &outcome.trace_id,
                    revision,
                    sequence,
                    support,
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

    pub fn query_eval_outcomes(&self, source: &ExtensionId, query: &EvalQuery) -> Result<EvalPage> {
        let transaction = self.connection.unchecked_transaction()?;
        Self::query_eval_outcomes_in(&transaction, source, query)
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
        let schema: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if schema < 15 {
            return Ok(page);
        }
        let (detail_flag, snapshot) = detail_metadata(connection, schema)?;
        let mut statement = connection.prepare(&format!(
            "SELECT e.trace_id,e.revision,e.outcome_json,{detail_flag} FROM agenturm_eval_outcomes e
                 WHERE e.trace_source_id=?1 AND e.outcome_json IS NOT NULL
                   AND (?2 IS NULL OR e.trace_id=?2)
                   AND (?3 IS NULL OR e.revision<?3)
                   AND (?4 IS NULL OR e.trace_id>?4)
                   AND (?2 IS NOT NULL OR e.revision=(SELECT MAX(newest.revision)
                        FROM agenturm_eval_outcomes newest
                        WHERE newest.trace_source_id=e.trace_source_id AND newest.trace_id=e.trace_id))
                   AND EXISTS(SELECT 1 FROM agenturm_observations o
                        WHERE o.source_id=e.trace_source_id AND o.scope='session'
                        AND json_extract(o.kind_json,'$.kind')='trace_span'
                        AND json_extract(o.kind_json,'$.trace_id')=e.trace_id)
                 ORDER BY e.trace_id ASC,e.revision DESC LIMIT ?5",
        ))?;
        let rows = statement.query_map(
            params![source.as_str(), trace, before, after, limit + 1],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, u64>(1)?,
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
            let outcome: EvalOutcome = serde_json::from_str(&content)
                .map_err(|_| StoreError::Invalid("stored evaluation metadata is invalid"))?;
            outcome.validate()?;
            if outcome.trace_id != trace_id {
                return Err(StoreError::Invalid(
                    "stored evaluation trace identity differs",
                ));
            }
            page.outcomes.push(RetainedEvalOutcome {
                trace_source_id: source.clone(),
                revision,
                detail_selection: detail_selection(
                    snapshot, receipt_id, source, &trace_id, revision,
                ),
                outcome,
            });
        }
        Ok(page)
    }

    pub fn query_selected_eval_outcomes(
        &self,
        source: &ExtensionId,
        query: &SelectedEvalQuery,
    ) -> Result<Option<SelectedEvalPage>> {
        if self.format == crate::StoreFormat::Compact {
            return crate::v2_projections::query_selected_eval_outcomes(
                &self.connection,
                source,
                query,
            );
        }
        if !source.as_str().starts_with("otlp.")
            || !valid_trace_id(&query.trace_id)
            || matches!(&query.view, EvalQuery::History { trace_id, .. } if trace_id != &query.trace_id)
        {
            return Err(StoreError::Invalid("invalid selected evaluation trace"));
        }
        let transaction = self.connection.unchecked_transaction()?;
        let (_, watermark) =
            retention::resolve_read_snapshot(&transaction, Some(query.evidence_snapshot))?;
        let retained: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM agenturm_observations o
                JOIN agenturm_history_batches b ON b.request_id=o.request_id
                WHERE o.source_id=?1 AND o.scope='session'
                  AND json_extract(o.kind_json,'$.kind')='trace_span'
                  AND json_extract(o.kind_json,'$.trace_id')=?2 AND b.sequence<=?3)",
            params![source.as_str(), query.trace_id, watermark],
            |row| row.get(0),
        )?;
        if !retained {
            return Ok(None);
        }
        let page = Self::query_eval_outcomes_in(&transaction, source, &query.view)?;
        let schema: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let current_revision = if schema < 15 {
            None
        } else {
            transaction.query_row(
                "SELECT MAX(revision) FROM agenturm_eval_outcomes
                 WHERE trace_source_id=?1 AND trace_id=?2 AND outcome_json IS NOT NULL",
                params![source.as_str(), query.trace_id],
                |row| row.get(0),
            )?
        };
        Ok(Some(SelectedEvalPage {
            current_revision,
            page,
        }))
    }

    /// Read the latest retained evaluation and its trace membership from one
    /// SQLite snapshot. This point query always reads current state.
    pub fn eval_outcome(
        &self,
        source: &ExtensionId,
        trace_id: &str,
    ) -> Result<Option<RetainedEvalOutcome>> {
        if !source.as_str().starts_with("otlp.") || !valid_trace_id(trace_id) {
            return Err(StoreError::Invalid("invalid evaluation trace source or ID"));
        }
        let transaction = self.connection.unchecked_transaction()?;
        let schema: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if schema < 15 || !retained_trace(&transaction, source, trace_id)? {
            return Ok(None);
        }
        let (detail_flag, snapshot) = detail_metadata(&transaction, schema)?;
        let row: Option<(u64, Option<String>, Option<String>)> = transaction
            .query_row(
                &format!(
                    "SELECT e.revision,e.outcome_json,{detail_flag} FROM agenturm_eval_outcomes e
                 WHERE e.trace_source_id=?1 AND e.trace_id=?2
                 ORDER BY e.revision DESC LIMIT 1"
                ),
                params![source.as_str(), trace_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((revision, Some(content), receipt_id)) = row else {
            return Ok(None);
        };
        let outcome: EvalOutcome = serde_json::from_str(&content)
            .map_err(|_| StoreError::Invalid("stored evaluation metadata is invalid"))?;
        outcome.validate()?;
        if outcome.trace_id != trace_id {
            return Err(StoreError::Invalid(
                "stored evaluation trace identity differs",
            ));
        }
        Ok(Some(RetainedEvalOutcome {
            trace_source_id: source.clone(),
            revision,
            detail_selection: detail_selection(snapshot, receipt_id, source, trace_id, revision),
            outcome,
        }))
    }
}

fn detail_metadata(
    connection: &Connection,
    version: i64,
) -> Result<(&'static str, Option<ReadSnapshot>)> {
    if version < 17 {
        return Ok(("NULL", None));
    }
    let (snapshot, _) = retention::resolve_read_snapshot(connection, None)?;
    Ok((
        "(SELECT admission.receipt_id FROM agenturm_eval_details d
            JOIN agenturm_eval_detail_admissions AS admission
                ON admission.sequence=d.admitted_sequence AND admission.trace_source_id=d.trace_source_id
            WHERE d.trace_source_id=e.trace_source_id AND d.trace_id=e.trace_id
              AND d.revision=e.revision AND d.detail_json IS NOT NULL)",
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

pub(super) fn valid_trace_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && value.bytes().any(|byte| byte != b'0')
}

fn valid_label(value: &str) -> bool {
    if !value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        || value.len() > MAX_METADATA_LABEL_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/@+-".contains(&byte))
    {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    !lower.split([':', '/', '@']).any(|part| {
        [
            "sk-",
            "sk_live_",
            "sk_test_",
            "ghp_",
            "github_pat_",
            "akia",
            "xoxb-",
            "xoxp-",
        ]
        .iter()
        .any(|prefix| part.starts_with(prefix))
    })
}

fn retained_trace(connection: &Connection, source: &ExtensionId, trace_id: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agenturm_observations WHERE source_id=?1 AND scope='session'
            AND json_extract(kind_json,'$.kind')='trace_span'
            AND json_extract(kind_json,'$.trace_id')=?2)",
        params![source.as_str(), trace_id],
        |row| row.get(0),
    )?)
}

pub(super) fn create_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE agenturm_eval_outcomes (
            trace_source_id TEXT NOT NULL,
            trace_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK(typeof(revision) = 'integer' AND revision > 0),
            outcome_digest BLOB NOT NULL CHECK(length(outcome_digest)=32),
            outcome_json TEXT,
            PRIMARY KEY (trace_source_id,trace_id,revision),
            UNIQUE (trace_source_id,trace_id,outcome_digest)
         ) WITHOUT ROWID;",
    )?;
    connection.execute_batch(TRACE_LOOKUP_INDEX)?;
    Ok(())
}

pub(super) fn validate_trace_index(connection: &Connection) -> Result<()> {
    let sql: String = connection.query_row(
        "SELECT sql FROM sqlite_schema WHERE type='index' AND name='agenturm_observations_by_trace'",
        [],
        |row| row.get(0),
    )?;
    if sql != TRACE_LOOKUP_INDEX {
        return Err(StoreError::UnrecognizedDatabase);
    }
    Ok(())
}

pub(super) fn purge_unretained(connection: &Connection) -> Result<()> {
    // Keep the digest and revision as a replay receipt after dropping the
    // payload. A newer span may arrive with the same trace identity.
    connection.execute(
        "UPDATE agenturm_eval_outcomes AS evaluation SET outcome_json=NULL
         WHERE outcome_json IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM agenturm_observations
            WHERE source_id=evaluation.trace_source_id AND scope='session'
              AND json_extract(kind_json,'$.kind')='trace_span'
              AND json_extract(kind_json,'$.trace_id')=evaluation.trace_id
         )",
        [],
    )?;
    Ok(())
}
