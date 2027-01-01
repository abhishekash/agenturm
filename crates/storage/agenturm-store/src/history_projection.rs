//! Closed observation metadata filters sharing retained history's cursor and watermark.

use super::*;
use agenturm_kernel::retained_history::{FailureKind, FindingProjection, HistoryProjection};

impl Store {
    /// Read current review evidence at the pinned watermark. Corrections can
    /// move an event to a different owner, turn, or part of the timeline.
    /// `None` means this format only supports the raw historical read.
    pub fn query_review_history(
        &self,
        query: &ObservationQuery,
        turn_id: Option<&str>,
        worker_filter: Option<Option<&str>>,
    ) -> Result<Option<ObservationPage>> {
        if self.format == StoreFormat::Compact {
            return Ok(None);
        }
        let transaction = self.connection.unchecked_transaction()?;
        let version: i64 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match version {
            // These archives predate the retirement ledger used by the projection.
            8 | 9 => return Ok(None),
            10..=SCHEMA_VERSION => {}
            _ => return Err(StoreError::UnsupportedSchema(version)),
        }
        Self::query_history_in(
            &transaction,
            query,
            turn_id,
            worker_filter,
            TraceLink::Review,
            None,
            false,
        )
        .map(Some)
    }

    pub fn query_projected_history(
        &self,
        query: &ObservationQuery,
        projection: &HistoryProjection,
        turn_id: Option<&str>,
        worker_filter: Option<Option<&str>>,
        allowed_sources: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<ObservationPage> {
        validate_projection(query, projection)?;
        if worker_filter.is_some() && turn_id.is_none() {
            return Err(StoreError::Invalid("worker history requires a native turn"));
        }
        let transaction = self.connection.unchecked_transaction()?;
        Self::query_history_in(
            &transaction,
            query,
            turn_id,
            worker_filter,
            TraceLink::Projected(projection),
            allowed_sources,
            false,
        )
    }

    pub fn query_retained_findings(
        &self,
        query: &ObservationQuery,
        projection: FindingProjection,
        turn_id: Option<&str>,
        worker_filter: Option<Option<&str>>,
    ) -> Result<ObservationPage> {
        if worker_filter.is_some() && turn_id.is_none() {
            return Err(StoreError::Invalid("worker history requires a native turn"));
        }
        if self.format == StoreFormat::Compact {
            return v2_projections::query_retained_findings(
                &self.connection,
                query,
                projection,
                turn_id,
                worker_filter,
            );
        }
        let transaction = self.connection.unchecked_transaction()?;
        Self::query_history_in(
            &transaction,
            query,
            turn_id,
            worker_filter,
            TraceLink::Findings(projection),
            None,
            false,
        )
    }
}

/// Both storage formats retain this closed kind JSON. The SQL predicate and
/// the typed classifiers must agree; cursor verification uses the same SQL.
pub(super) fn finding_predicate(
    projection: FindingProjection,
    alias: &str,
    source: &str,
) -> String {
    let json = format!("{alias}.kind_json");
    let kind = format!("json_extract({json},'$.kind')");
    let result = format!("json_extract({json},'$.result')");
    let predicates = [
        (
            FailureKind::Lifecycle,
            format!(
                "{kind}='lifecycle' AND json_extract({json},'$.state') IN ('failed','interrupted')"
            ),
        ),
        (
            FailureKind::Tool,
            format!("{kind}='tool' AND {result} IN ('failed','denied')"),
        ),
        (
            FailureKind::Mcp,
            format!("{kind}='mcp_call' AND {result} IN ('failed','denied')"),
        ),
        (
            FailureKind::Check,
            format!("{kind}='check' AND {result}='failed'"),
        ),
        (
            FailureKind::Trace,
            format!("{kind}='trace_span' AND json_extract({json},'$.status')='error'"),
        ),
        (
            FailureKind::Log,
            format!(
                "{kind}='otlp_error_log' OR ({kind}='otlp_activity_log' AND json_extract({json},'$.reported_error')=1)"
            ),
        ),
    ];
    let failures = predicates
        .into_iter()
        .filter(|(kind, _)| !matches!(projection, FindingProjection::Failures(Some(wanted)) if *kind != wanted))
        .map(|(_, predicate)| format!("({predicate})"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let FindingProjection::Findings { include_reviews } = projection else {
        return failures;
    };
    // Keep successful session spans from telemetry: they can support a
    // failed evaluation even though the span itself is not a finding.
    let review_visibility = if include_reviews {
        "1".into()
    } else {
        format!(
            "NOT (substr({source},1,13)='review.codex.'
              AND length({source})=77 AND substr({source},14) NOT GLOB '*[^0-9a-f]*')"
        )
    };
    format!(
        "{review_visibility} AND (
            {failures}
            OR {kind}='diagnostic'
            OR ({kind}='internal_review' AND json_extract({json},'$.state')='interrupted')
            OR ({kind}='native_request' AND json_extract({json},'$.state')='requested')
            OR ({kind}='trace_span' AND substr({source},1,5)='otlp.' AND {alias}.scope='session')
        )",
    )
}

pub(super) fn legacy_finding_filter(
    connection: &Connection,
    projection: FindingProjection,
) -> Result<String> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let retired = if version >= 10 {
        "AND NOT EXISTS (
            SELECT 1 FROM agenturm_retired_observations retired
            WHERE retired.source_id=observation.source_id AND retired.event_id=observation.event_id
              AND retired.revision>observation.revision
        )"
    } else {
        ""
    };
    let eligible = finding_predicate(projection, "observation", "observation.source_id");
    // A correction may change the kind, outcome, timestamp or native scope.
    // Resolve revisions by the admitted record key, without the page/scope filter.
    Ok(format!(
        "({eligible}) AND NOT EXISTS (
            SELECT 1 FROM agenturm_observations correction
            JOIN agenturm_history_batches correction_batch
              ON correction_batch.request_id=correction.request_id
            WHERE correction.source_id=observation.source_id AND correction.event_id=observation.event_id
              AND correction.revision>observation.revision AND correction_batch.sequence<=?1
        ) {retired}",
    ))
}

fn validate_projection(query: &ObservationQuery, projection: &HistoryProjection) -> Result<()> {
    match projection {
        HistoryProjection::Traces { trace_id: Some(id) }
        | HistoryProjection::Progress { trace_id: Some(id) } => {
            if !linked_trace::valid_trace_id(id)
                || !query
                    .harness_id
                    .as_deref()
                    .is_some_and(|source| source.starts_with("otlp."))
            {
                return Err(StoreError::Invalid(
                    "exact trace history requires a telemetry source and trace",
                ));
            }
        }
        HistoryProjection::Mcp { query: Some(term) }
            if !HistoryProjection::valid_mcp_query(term) =>
        {
            return Err(StoreError::Invalid("invalid MCP history search term"));
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn selection(projection: &HistoryProjection) -> (Option<&'static str>, Option<&str>) {
    let (name, filter) = match projection {
        HistoryProjection::Activity => ("activity", None),
        HistoryProjection::Traces { trace_id } => ("traces", trace_id.as_deref()),
        HistoryProjection::Progress { trace_id } => ("progress", trace_id.as_deref()),
        HistoryProjection::Mcp { query } => ("mcp", query.as_deref()),
        HistoryProjection::Usage => ("usage", None),
        HistoryProjection::Relationships => ("relationships", None),
        HistoryProjection::WorkflowAlerts => ("workflow_alerts", None),
        HistoryProjection::RequestTransitions => ("request_transitions", None),
        HistoryProjection::Permissions => ("permissions", None),
        HistoryProjection::WorkLog => ("work_log", None),
    };
    (Some(name), filter)
}

/// Shared between page selection and cursor verification. Both queries bind
/// the authorized read watermark to parameter 1.
pub(super) const WORKFLOW_ALERTS_FILTER: &str = "
    observation.scope='session'
    AND substr(observation.source_id,1,5)<>'otlp.'
    AND json_extract(observation.kind_json,'$.kind') IN ('lifecycle','usage','reported_cost')
    AND NOT EXISTS (
        SELECT 1 FROM agenturm_observations correction
        JOIN agenturm_history_batches correction_batch
          ON correction_batch.request_id=correction.request_id
        WHERE correction.source_id=observation.source_id AND correction.event_id=observation.event_id
          AND correction.revision>observation.revision AND correction_batch.sequence<=?1
    )
    AND NOT EXISTS (
        SELECT 1 FROM agenturm_retired_observations retired
        WHERE retired.source_id=observation.source_id AND retired.event_id=observation.event_id
          AND retired.revision>observation.revision
    )";

macro_rules! retained_session_facts {
    ($kinds:literal) => {
        concat!("observation.scope='session' AND (", $kinds, ") ", "AND NOT EXISTS (
        SELECT 1 FROM agenturm_observations correction
        JOIN agenturm_history_batches correction_batch
          ON correction_batch.request_id=correction.request_id
        WHERE correction.source_id=observation.source_id AND correction.event_id=observation.event_id
          AND correction.revision>observation.revision AND correction_batch.sequence<=?1
    )
    AND NOT EXISTS (
        SELECT 1 FROM agenturm_retired_observations retired
        WHERE retired.source_id=observation.source_id AND retired.event_id=observation.event_id
          AND retired.revision>observation.revision
    )")
    };
}

pub(super) const REQUEST_TRANSITIONS_FILTER: &str = retained_session_facts!(
    "json_extract(observation.kind_json,'$.kind') IN ('lifecycle','native_request','permission_decision')"
);
pub(super) const PERMISSIONS_FILTER: &str = retained_session_facts!(
    "json_extract(observation.kind_json,'$.kind')='permission_decision'
     OR (json_extract(observation.kind_json,'$.kind')='native_request'
         AND json_extract(observation.kind_json,'$.request_kind')='approval')"
);

pub(super) const REVIEW_FILTER: &str = retained_session_facts!("1");

/// Work-log kinds only. Mirrors the app work-log projection exclusions:
/// usage/cost/metrics/host/trace-internal records never become actions,
/// so they must not consume the bounded page either.
pub(super) const WORK_LOG_FILTER: &str = "
    json_extract(observation.kind_json,'$.kind') NOT IN (
        'usage','credit_usage','reported_cost','span_token_usage',
        'metric_point','metric_descriptor','host_sample',
        'trace_span','trace_progress','trace_span_summary',
        'otlp_activity_log','otlp_error_log',
        'internal_review','relationship'
    )";

pub(super) enum CursorProjection<'a> {
    History(&'a HistoryProjection),
    FindingFilter(&'a str),
}

pub(super) fn require_cursor(
    connection: &Connection,
    query: &ObservationQuery,
    projection: CursorProjection<'_>,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    receipt_watermark: i64,
) -> Result<()> {
    const INVALID: StoreError =
        StoreError::Invalid("history cursor does not match the projected scope");
    let Some(position) = query.before.as_ref() else {
        return Ok(());
    };
    if matches!(projection, CursorProjection::History(_))
        && agenturm_kernel::is_host_source(&position.harness_id)
        || query
            .harness_id
            .as_ref()
            .is_some_and(|id| id != &position.harness_id)
        || allowed_sources
            .is_some_and(|sources| !sources.iter().any(|id| id.as_str() == position.harness_id))
    {
        return Err(INVALID);
    }
    let projection_filter = match projection {
        CursorProjection::History(HistoryProjection::WorkflowAlerts) => WORKFLOW_ALERTS_FILTER,
        CursorProjection::History(HistoryProjection::RequestTransitions) => {
            REQUEST_TRANSITIONS_FILTER
        }
        CursorProjection::History(HistoryProjection::Permissions) => PERMISSIONS_FILTER,
        CursorProjection::History(HistoryProjection::WorkLog) => WORK_LOG_FILTER,
        CursorProjection::FindingFilter(filter) => filter,
        _ => "1",
    };
    let sql = format!(
        "SELECT observation.kind_json
           FROM agenturm_observations AS observation
           JOIN agenturm_history_batches AS history_batch ON history_batch.request_id=observation.request_id
          WHERE history_batch.sequence<=?1
            AND observation.source_id=?2 AND observation.event_id=?3 AND observation.revision=?4
            AND observation.observed_at_unix_ns=?5
            AND (?6 IS NULL OR observation.session_id=?6)
            AND (?7 IS NULL OR observation.turn_id=?7)
            AND (?8=0 OR observation.worker_id IS ?9)
            AND ({projection_filter})",
    );
    let kind_json = connection
        .query_row(
            &sql,
            params![
                receipt_watermark,
                position.harness_id,
                position.event_id,
                i64::from(position.revision),
                position.observed_at_unix_ns as i64,
                query.session_id,
                turn_id,
                worker_filter.is_some(),
                worker_filter.flatten(),
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(INVALID)?;
    if let CursorProjection::History(projection) = projection {
        let kind = serde_json::from_str::<ObservationKind>(&kind_json)?;
        if !matches_projection(&kind, projection) {
            return Err(INVALID);
        }
    }
    Ok(())
}

const INVALID_PROJECTED_CURSOR: StoreError =
    StoreError::Invalid("history cursor does not match the projected scope");

/// Review reads use their own retained-session filter (including any corrected
/// revision) rather than a `HistoryProjection` variant.
pub(super) fn projected_cursor_kind(
    connection: &Connection,
    query: &ObservationQuery,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    receipt_watermark: i64,
    filter: &str,
) -> Result<Option<ObservationKind>> {
    let Some(position) = query.before.as_ref() else {
        return Ok(None);
    };
    if agenturm_kernel::is_host_source(&position.harness_id)
        || query
            .harness_id
            .as_ref()
            .is_some_and(|id| id != &position.harness_id)
        || allowed_sources
            .is_some_and(|sources| !sources.iter().any(|id| id.as_str() == position.harness_id))
    {
        return Err(INVALID_PROJECTED_CURSOR);
    }
    let sql = format!(
        "SELECT observation.kind_json
           FROM agenturm_observations AS observation
           JOIN agenturm_history_batches AS history_batch ON history_batch.request_id=observation.request_id
          WHERE history_batch.sequence<=?1
            AND observation.source_id=?2 AND observation.event_id=?3 AND observation.revision=?4
            AND observation.observed_at_unix_ns=?5
            AND (?6 IS NULL OR observation.session_id=?6)
            AND (?7 IS NULL OR observation.turn_id=?7)
            AND (?8=0 OR observation.worker_id IS ?9)
            AND ({filter})",
    );
    let kind_json = connection
        .query_row(
            &sql,
            params![
                receipt_watermark,
                position.harness_id,
                position.event_id,
                i64::from(position.revision),
                position.observed_at_unix_ns as i64,
                query.session_id,
                turn_id,
                worker_filter.is_some(),
                worker_filter.flatten(),
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(INVALID_PROJECTED_CURSOR)?;
    Ok(Some(serde_json::from_str(&kind_json)?))
}

fn matches_projection(kind: &ObservationKind, projection: &HistoryProjection) -> bool {
    match (kind, projection) {
        (ObservationKind::HostSample(_), _) => false,
        (ObservationKind::PermissionDecision(_), HistoryProjection::Permissions) => true,
        (ObservationKind::NativeRequest(request), HistoryProjection::Permissions) => {
            request.request_kind == agenturm_kernel::native_review::NativeRequestKind::Approval
        }
        (
            ObservationKind::Lifecycle { .. }
            | ObservationKind::NativeRequest(_)
            | ObservationKind::PermissionDecision(_),
            HistoryProjection::RequestTransitions,
        ) => true,
        (
            ObservationKind::TraceSpanSummary(_) | ObservationKind::MetricDescriptor(_),
            HistoryProjection::Activity,
        ) => false,
        (_, HistoryProjection::Activity) => true,
        (ObservationKind::TraceSpan(span), HistoryProjection::Traces { trace_id }) => {
            trace_id.as_ref().is_none_or(|id| id == &span.trace_id)
        }
        (ObservationKind::SpanTokenUsage(usage), HistoryProjection::Traces { trace_id }) => {
            trace_id
                .as_ref()
                .is_none_or(|id| id == &usage.span.trace_id)
        }
        (ObservationKind::TraceProgress(progress), HistoryProjection::Traces { trace_id }) => {
            trace_id.as_ref().is_none_or(|id| id == &progress.trace_id)
        }
        (ObservationKind::TraceProgress(progress), HistoryProjection::Progress { trace_id }) => {
            trace_id.as_ref().is_none_or(|id| id == &progress.trace_id)
        }
        (
            ObservationKind::McpCall {
                server,
                tool,
                method,
                result,
                ..
            },
            HistoryProjection::Mcp { query },
        ) => query.as_ref().is_none_or(|query| {
            let folded = query.to_ascii_lowercase();
            [
                server.as_deref(),
                tool.as_deref(),
                Some(method.as_str()),
                Some(result.as_str()),
            ]
            .into_iter()
            .flatten()
            .any(|label| label.to_ascii_lowercase().contains(&folded))
        }),
        (
            ObservationKind::Usage { .. }
            | ObservationKind::CreditUsage { .. }
            | ObservationKind::ReportedCost(_)
            | ObservationKind::SpanTokenUsage(_),
            HistoryProjection::Usage,
        ) => true,
        (
            ObservationKind::Relationship { .. }
            | ObservationKind::WorkerSpawn(_)
            | ObservationKind::WorkerLaunch(_),
            HistoryProjection::Relationships,
        ) => true,
        (
            ObservationKind::Lifecycle { .. }
            | ObservationKind::Usage { .. }
            | ObservationKind::ReportedCost(_),
            HistoryProjection::WorkflowAlerts,
        ) => true,
        (_, HistoryProjection::WorkLog) => !matches!(
            kind,
            ObservationKind::Usage { .. }
                | ObservationKind::CreditUsage { .. }
                | ObservationKind::ReportedCost(_)
                | ObservationKind::SpanTokenUsage(_)
                | ObservationKind::MetricPoint(_)
                | ObservationKind::MetricDescriptor(_)
                | ObservationKind::HostSample(_)
                | ObservationKind::TraceSpan(_)
                | ObservationKind::TraceProgress(_)
                | ObservationKind::TraceSpanSummary(_)
                | ObservationKind::OtlpActivityLog(_)
                | ObservationKind::OtlpErrorLog(_)
                | ObservationKind::InternalReview(_)
                | ObservationKind::Relationship { .. }
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::telemetry_summary::TraceSpanSummary;
    use agenturm_kernel::{McpMethod, SpanTokenUsage, TraceSpan, TraceSpanIdentity, TraceStatus};

    fn commit(
        store: &mut Store,
        source: &ExtensionId,
        rows: &[Observation],
        previous: Option<&str>,
        cursor: &str,
    ) {
        store
            .commit(source.as_str(), previous, cursor, rows)
            .unwrap();
    }

    fn event(
        source: &ExtensionId,
        id: &str,
        stamp: u64,
        kind: KernelObservationKind,
    ) -> Observation {
        Observation {
            harness_id: source.clone(),
            event_id: id.into(),
            revision: 0,
            identity: agenturm_kernel::ObservationIdentity::session("fixture"),
            observed_at_unix_ns: stamp,
            kind,
        }
    }

    fn span(source: &ExtensionId, trace_id: &str, span_id: &str, stamp: u64) -> [Observation; 2] {
        let id = format!("otlp:{trace_id}:{span_id}");
        [
            event(
                source,
                &id,
                stamp,
                KernelObservationKind::TraceSpan(TraceSpan {
                    trace_id: trace_id.into(),
                    span_id: span_id.into(),
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: 1,
                    status: TraceStatus::Ok,
                }),
            ),
            event(
                source,
                &format!("{id}:summary"),
                stamp,
                KernelObservationKind::TraceSpanSummary(TraceSpanSummary {
                    trace_id: trace_id.into(),
                    span_id: span_id.into(),
                    agent_run: false,
                    reported_error: false,
                }),
            ),
        ]
    }

    fn lifecycle(source: &ExtensionId, id: &str, stamp: u64, state: &str) -> Observation {
        let mut row = event(
            source,
            id,
            stamp,
            KernelObservationKind::Lifecycle {
                state: state.into(),
                reason_code: None,
            },
        );
        row.identity.turn_id = Some("turn-one".into());
        row
    }

    fn worker_spawn(source: &ExtensionId) -> Observation {
        let mut row = event(
            source,
            "spawn",
            20,
            KernelObservationKind::WorkerSpawn(agenturm_kernel::WorkerSpawn {
                child_worker_id: "child-worker".into(),
            }),
        );
        row.revision = 1;
        row.identity.worker_id = Some("parent-worker".into());
        row.identity.turn_id = Some("parent-turn".into());
        row.identity.operation_id = Some("parent-operation".into());
        row
    }

    fn worker_launch(source: &ExtensionId) -> Observation {
        let mut row = event(
            source,
            "launch",
            25,
            KernelObservationKind::WorkerLaunch(agenturm_kernel::WorkerLaunch {
                child_worker_id: "launched-worker".into(),
            }),
        );
        row.revision = 1;
        row.identity.worker_id = Some("parent-worker".into());
        row.identity.turn_id = Some("parent-turn".into());
        row.identity.operation_id = Some("parent-operation".into());
        row
    }

    #[test]
    fn worker_spawn_round_trips_through_the_relationship_projection() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let spawn = worker_spawn(&source);
        let mut edge = event(
            &source,
            "session-edge",
            10,
            KernelObservationKind::Relationship {
                relationship_kind: agenturm_kernel::RelationshipKind::Delegated,
                parent_session_id: "fixture".into(),
            },
        );
        edge.identity.session_id = Some("other-session".into());
        commit(
            &mut store,
            &source,
            &[spawn.clone(), edge.clone()],
            None,
            "first",
        );

        let query = ObservationQuery::latest(1);
        let projection = HistoryProjection::Relationships;
        let allowed = [source].into_iter().collect();
        let page = store
            .query_projected_history(&query, &projection, None, None, Some(&allowed))
            .unwrap();
        assert_eq!(page.observations, [spawn]);
        let older = ObservationQuery {
            snapshot_id: Some(page.snapshot_id),
            before: Some(page.older_position().unwrap()),
            ..query
        };
        let page = store
            .query_projected_history(&older, &projection, None, None, Some(&allowed))
            .unwrap();
        assert_eq!(page.observations, [edge]);

        let sessions = store.query_sessions(&SessionQuery::latest(2)).unwrap();
        let parent = &sessions.sessions[0];
        assert_eq!(parent.session_id, "fixture");
        assert!(parent.parent_session_id.is_none());
        assert!(parent.relationship_kind.is_none());
    }

    #[test]
    fn trace_projection_includes_only_matching_spans_and_their_usage() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let trace_id = "a".repeat(32);
        let span_id = "1".repeat(16);
        let mut rows = span(&source, &trace_id, &span_id, 10).to_vec();
        rows.push(event(
            &source,
            &format!("otlp-usage:{trace_id}:{span_id}"),
            10,
            KernelObservationKind::SpanTokenUsage(SpanTokenUsage {
                span: TraceSpanIdentity {
                    trace_id: trace_id.clone(),
                    span_id: span_id.clone(),
                },
                target_source_id: None,
                input_tokens: Some(12),
                output_tokens: Some(4),
                cache_read_input_tokens: None,
                cache_write_input_tokens: None,
                reasoning_output_tokens: None,
                total_tokens: Some(16),
            }),
        ));
        rows.extend(span(&source, &"b".repeat(32), &"2".repeat(16), 20));
        commit(&mut store, &source, &rows, None, "first");

        let page = store
            .query_projected_history(
                &ObservationQuery {
                    harness_id: Some(source.as_str().into()),
                    ..ObservationQuery::latest(10)
                },
                &HistoryProjection::Traces {
                    trace_id: Some(trace_id.clone()),
                },
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(page.observations.len(), 2);
        assert!(page.observations.iter().any(|row| matches!(
            &row.kind,
            KernelObservationKind::TraceSpan(span) if span.trace_id == trace_id
        )));
        assert!(page.observations.iter().any(|row| matches!(
            &row.kind,
            KernelObservationKind::SpanTokenUsage(usage)
                if usage.span.trace_id == trace_id && usage.input_tokens == Some(12)
        )));
    }

    #[test]
    fn worker_spawn_admission_requires_exact_parent_operation() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let row = worker_spawn(&source);
        let batch =
            ObservationBatch::from_observations(source.as_str(), None, "first", &[row]).unwrap();
        let mut missing_turn = batch.clone();
        missing_turn.observations[0].identity.turn_id = None;
        let mut missing_operation = batch.clone();
        missing_operation.observations[0].identity.operation_id = None;
        let mut self_spawn = batch;
        self_spawn.observations[0].identity.worker_id = Some("child-worker".into());
        for invalid in [missing_turn, missing_operation, self_spawn] {
            assert!(matches!(
                store.commit_batch(&invalid),
                Err(StoreError::Invalid(
                    "worker spawn ID or parent operation identity is invalid"
                ))
            ));
        }
        assert!(store.source_cursor(source.as_str()).unwrap().is_none());
        assert!(
            serde_json::from_str::<ObservationKind>(
                r#"{"kind":"worker_spawn","child_worker_id":"child","body":"unexpected"}"#,
            )
            .is_err()
        );
    }

    #[test]
    fn worker_launch_round_trips_through_the_relationship_projection() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let launch = worker_launch(&source);
        let mut edge = event(
            &source,
            "session-edge",
            10,
            KernelObservationKind::Relationship {
                relationship_kind: agenturm_kernel::RelationshipKind::Delegated,
                parent_session_id: "fixture".into(),
            },
        );
        edge.identity.session_id = Some("other-session".into());
        commit(
            &mut store,
            &source,
            &[launch.clone(), edge.clone()],
            None,
            "first",
        );

        let query = ObservationQuery::latest(1);
        let projection = HistoryProjection::Relationships;
        let allowed = [source].into_iter().collect();
        let page = store
            .query_projected_history(&query, &projection, None, None, Some(&allowed))
            .unwrap();
        assert_eq!(page.observations, [launch]);
        let older = ObservationQuery {
            snapshot_id: Some(page.snapshot_id),
            before: Some(page.older_position().unwrap()),
            ..query
        };
        let page = store
            .query_projected_history(&older, &projection, None, None, Some(&allowed))
            .unwrap();
        assert_eq!(page.observations, [edge]);
    }

    #[test]
    fn worker_launch_admission_requires_exact_parent_operation() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let row = worker_launch(&source);
        let batch =
            ObservationBatch::from_observations(source.as_str(), None, "first", &[row]).unwrap();
        let mut missing_turn = batch.clone();
        missing_turn.observations[0].identity.turn_id = None;
        let mut missing_operation = batch.clone();
        missing_operation.observations[0].identity.operation_id = None;
        let mut self_launch = batch;
        self_launch.observations[0].identity.worker_id = Some("launched-worker".into());
        for invalid in [missing_turn, missing_operation, self_launch] {
            assert!(matches!(
                store.commit_batch(&invalid),
                Err(StoreError::Invalid(
                    "worker launch ID or parent operation identity is invalid"
                ))
            ));
        }
        assert!(store.source_cursor(source.as_str()).unwrap().is_none());
        assert!(
            serde_json::from_str::<ObservationKind>(
                r#"{"kind":"worker_launch","child_worker_id":"child","body":"unexpected"}"#,
            )
            .is_err()
        );
    }

    #[test]
    fn workflow_projection_checks_corrections_before_scope_and_limit() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let denied = ExtensionId::parse("harness.denied").unwrap();
        let prior = lifecycle(&source, "turn-outcome", 1000, "failed");
        let mut sibling = lifecycle(&source, "sibling", 900, "completed");
        sibling.identity.worker_id = Some("sibling-worker".into());
        commit(
            &mut store,
            &source,
            &[prior.clone(), sibling.clone()],
            None,
            "first",
        );
        commit(
            &mut store,
            &denied,
            &[lifecycle(&denied, "foreign", 5000, "failed")],
            None,
            "denied",
        );
        let query = ObservationQuery::latest(1);
        let projection = HistoryProjection::WorkflowAlerts;
        let allowed = [source.clone()].into_iter().collect();
        let old = store
            .query_projected_history(&query, &projection, None, None, Some(&allowed))
            .unwrap();
        assert_eq!(old.observations.as_slice(), std::slice::from_ref(&prior));
        let mut corrected = lifecycle(&source, "turn-outcome", 42, "completed");
        corrected.revision = 1;
        corrected.identity.worker_id = Some("corrected-worker".into());
        commit(
            &mut store,
            &source,
            &[corrected.clone()],
            Some("first"),
            "correction",
        );

        let page = store
            .query_projected_history(&query, &projection, None, None, Some(&allowed))
            .unwrap();
        assert_eq!(page.observations, [sibling]);
        let cursor = page.older_position().unwrap();
        let older = ObservationQuery {
            before: Some(cursor),
            snapshot_id: Some(page.snapshot_id),
            ..query.clone()
        };
        assert_eq!(
            store
                .query_projected_history(&older, &projection, None, None, Some(&allowed))
                .unwrap()
                .observations,
            [corrected],
        );
        let scope = ObservationQuery {
            harness_id: Some(source.as_str().into()),
            session_id: Some("fixture".into()),
            ..query.clone()
        };
        let main = store
            .query_projected_history(
                &scope,
                &projection,
                Some("turn-one"),
                Some(None),
                Some(&allowed),
            )
            .unwrap();
        assert!(main.observations.is_empty());
        let pinned = ObservationQuery {
            snapshot_id: Some(old.snapshot_id),
            ..scope
        };
        assert_eq!(
            store
                .query_projected_history(
                    &pinned,
                    &projection,
                    Some("turn-one"),
                    Some(None),
                    Some(&allowed)
                )
                .unwrap()
                .observations,
            [prior],
        );
        let forged = ObservationQuery {
            before: Some(agenturm_kernel::ObservationPosition {
                snapshot_id: page.snapshot_id,
                ..old.older_position().unwrap()
            }),
            snapshot_id: Some(page.snapshot_id),
            ..query
        };
        assert!(
            store
                .query_projected_history(&forged, &projection, None, None, Some(&allowed))
                .is_err()
        );
    }

    #[test]
    fn workflow_projection_cannot_revive_a_superseded_retired_occurrence() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let prior = lifecycle(&source, "turn-outcome", 200, "failed");
        commit(&mut store, &source, &[prior], None, "initial");
        let prune = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        retention::prune_in(&prune, 150).unwrap();
        prune.commit().unwrap();
        let mut corrected = lifecycle(&source, "turn-outcome", 100, "completed");
        corrected.revision = 1;
        commit(
            &mut store,
            &source,
            &[corrected],
            Some("initial"),
            "correction",
        );
        let page = store
            .query_projected_history(
                &ObservationQuery::latest(1),
                &HistoryProjection::WorkflowAlerts,
                None,
                None,
                None,
            )
            .unwrap();
        assert!(page.observations.is_empty());
        assert!(!page.has_more);
    }

    #[test]
    fn exact_trace_returns_limit_one_span_through_later_summaries_and_foreign_spans() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let denied = ExtensionId::parse("otlp.denied").unwrap();
        let trace = "1".repeat(32);
        let other_trace = "2".repeat(32);
        let [older, older_summary] = span(&source, &trace, &"1".repeat(16), 19);
        let [newer, newer_summary] = span(&source, &trace, &"2".repeat(16), 20);
        let mut rows = vec![older.clone(), older_summary, newer.clone(), newer_summary];
        for stamp in 21..=30 {
            rows.extend(span(&source, &other_trace, &format!("{stamp:016x}"), stamp));
        }
        commit(&mut store, &source, &rows, None, "initial");
        commit(
            &mut store,
            &denied,
            &span(&denied, &trace, &"4".repeat(16), 40),
            None,
            "initial",
        );
        let query = ObservationQuery {
            harness_id: Some(source.as_str().into()),
            ..ObservationQuery::latest(1)
        };
        let projection = HistoryProjection::Traces {
            trace_id: Some(trace.clone()),
        };
        let allowed = BTreeSet::from([source.clone()]);
        let page = store
            .query_projected_history(&query, &projection, None, None, Some(&allowed))
            .unwrap();
        assert_eq!(page.observations, vec![newer]);
        assert!(page.has_more);
        let next_query = ObservationQuery {
            before: page.older_position(),
            snapshot_id: Some(page.snapshot_id),
            ..query.clone()
        };
        commit(
            &mut store,
            &source,
            &span(&source, &trace, &"5".repeat(16), 18),
            Some("initial"),
            "later",
        );
        let next = store
            .query_projected_history(&next_query, &projection, None, None, Some(&allowed))
            .unwrap();
        assert_eq!(next.observations, vec![older]);
        assert_eq!(next.snapshot_id, page.snapshot_id);
        assert!(!next.has_more);

        let other = HistoryProjection::Traces {
            trace_id: Some(other_trace),
        };
        assert!(matches!(
            store.query_projected_history(&next_query, &other, None, None, Some(&allowed)),
            Err(StoreError::Invalid(
                "history cursor does not match the projected scope"
            ))
        ));
        let wrong_epoch = agenturm_kernel::ReadSnapshot::new(
            page.snapshot_id.watermark(),
            Some("a".repeat(32).parse().unwrap()),
        );
        let mut replaced = next_query.clone();
        replaced.before.as_mut().unwrap().snapshot_id = wrong_epoch;
        replaced.snapshot_id = Some(wrong_epoch);
        assert!(matches!(
            store.query_projected_history(&replaced, &projection, None, None, Some(&allowed)),
            Err(StoreError::SnapshotReplaced)
        ));

        let activity = store
            .query_projected_history(
                &query,
                &HistoryProjection::Activity,
                None,
                None,
                Some(&allowed),
            )
            .unwrap();
        assert!(matches!(
            activity.observations[0].kind,
            KernelObservationKind::TraceSpan(_)
        ));
    }

    fn call(
        source: &ExtensionId,
        id: &str,
        stamp: u64,
        server: &str,
        tool: &str,
        result: &str,
        worker: Option<&str>,
    ) -> Observation {
        let mut row = event(
            source,
            id,
            stamp,
            KernelObservationKind::McpCall {
                server: Some(server.into()),
                tool: Some(tool.into()),
                method: McpMethod::ToolsCall,
                duration_ns: None,
                result: result.into(),
            },
        );
        row.identity.turn_id = Some("turn".into());
        row.identity.worker_id = worker.map(str::to_owned);
        row.identity.operation_id = Some(id.into());
        row
    }

    #[test]
    fn mcp_literal_search_pages_only_matches_within_exact_worker_scope_and_acl() {
        let mut store = Store::open(":memory:").unwrap();
        let allowed_source = ExtensionId::parse("harness.fixture").unwrap();
        let denied_source = ExtensionId::parse("harness.denied").unwrap();
        let older = call(&allowed_source, "older", 10, "a_B", "read", "failed", None);
        let newer = call(&allowed_source, "newer", 20, "read", "a_B", "denied", None);
        let unrelated = call(
            &allowed_source,
            "unrelated",
            30,
            "AxB",
            "write",
            "succeeded",
            None,
        );
        let sibling = call(
            &allowed_source,
            "sibling",
            40,
            "a_b",
            "read",
            "succeeded",
            Some("worker"),
        );
        let mut other_session = call(
            &allowed_source,
            "other-session",
            50,
            "a_b",
            "read",
            "succeeded",
            None,
        );
        other_session.identity.session_id = Some("second".into());
        let denied = call(
            &denied_source,
            "denied",
            60,
            "a_b",
            "read",
            "succeeded",
            None,
        );
        commit(
            &mut store,
            &allowed_source,
            &[
                older.clone(),
                newer.clone(),
                unrelated.clone(),
                sibling.clone(),
                other_session,
            ],
            None,
            "initial",
        );
        commit(&mut store, &denied_source, &[denied], None, "initial");
        let allowed = BTreeSet::from([allowed_source.clone()]);
        let query = ObservationQuery {
            harness_id: Some(allowed_source.as_str().into()),
            session_id: Some("fixture".into()),
            ..ObservationQuery::latest(1)
        };
        let projection = |query: &str| HistoryProjection::Mcp {
            query: Some(query.into()),
        };
        let search = |query: &ObservationQuery, projection, worker| {
            store.query_projected_history(query, &projection, Some("turn"), worker, Some(&allowed))
        };
        let page = search(&query, projection("A_B"), Some(None)).unwrap();
        assert_eq!(page.observations, vec![newer]);
        assert!(page.has_more);
        let next_query = ObservationQuery {
            before: page.older_position(),
            snapshot_id: Some(page.snapshot_id),
            ..query.clone()
        };
        let next = search(&next_query, projection("A_B"), Some(None)).unwrap();
        assert_eq!(next.observations, vec![older]);
        assert!(!next.has_more);
        assert!(search(&next_query, projection("AxB"), Some(None)).is_err());
        assert!(search(&next_query, projection("A_B"), Some(Some("worker"))).is_err());
        assert_eq!(
            search(&query, projection("A_B"), None)
                .unwrap()
                .observations,
            vec![sibling.clone()]
        );
        assert_eq!(
            search(&query, projection("A_B"), Some(Some("worker")))
                .unwrap()
                .observations,
            vec![sibling]
        );
        assert_eq!(
            search(&query, projection("TOOLS/CALL"), Some(None))
                .unwrap()
                .observations,
            vec![unrelated]
        );
        assert_eq!(
            search(&query, projection("FAILED"), Some(None))
                .unwrap()
                .observations[0]
                .event_id,
            "older"
        );
        assert!(
            search(&query, projection("%"), None)
                .unwrap()
                .observations
                .is_empty()
        );

        // An all-source page still binds the broker's allowlist before its limit.
        let across = store
            .query_projected_history(
                &ObservationQuery::latest(1),
                &projection("A_B"),
                None,
                None,
                Some(&allowed),
            )
            .unwrap();
        assert_eq!(across.observations[0].harness_id, allowed_source);
        assert_eq!(across.observations[0].event_id, "other-session");
    }

    #[test]
    fn work_log_projection_excludes_telemetry_before_the_page_limit() {
        let mut store = Store::open(":memory:").unwrap();
        let source = ExtensionId::parse("harness.fixture").unwrap();
        // Newest rows are telemetry; the only work evidence is oldest. A
        // limit of 1 must still reach the work row, not stop at usage.
        let work = event(
            &source,
            "work",
            10,
            KernelObservationKind::Tool {
                category: "shell".into(),
                result: "succeeded".into(),
                operation: None,
            },
        );
        let usage = event(
            &source,
            "usage",
            20,
            KernelObservationKind::Usage {
                input_tokens: Some(1),
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: None,
            },
        );
        let metric = event(
            &source,
            "metric",
            30,
            KernelObservationKind::CreditUsage { nanocredits: 7 },
        );
        commit(
            &mut store,
            &source,
            &[work.clone(), usage, metric],
            None,
            "initial",
        );
        let query = ObservationQuery {
            harness_id: Some(source.as_str().into()),
            session_id: Some("fixture".into()),
            ..ObservationQuery::latest(1)
        };
        let page = store
            .query_projected_history(&query, &HistoryProjection::WorkLog, None, None, None)
            .unwrap();
        assert_eq!(page.observations, vec![work]);
        assert!(!page.has_more);
        // Cursor verification rejects a cursor into excluded telemetry.
        let snapshot = store
            .query_observations(&ObservationQuery::latest(3))
            .unwrap()
            .snapshot_id;
        let usage_cursor = ObservationQuery {
            before: Some(agenturm_kernel::ObservationPosition {
                observed_at_unix_ns: 20,
                harness_id: source.as_str().into(),
                event_id: "usage".into(),
                revision: 0,
                snapshot_id: snapshot,
            }),
            snapshot_id: Some(snapshot),
            ..ObservationQuery::latest(1)
        };
        assert!(
            store
                .query_projected_history(
                    &usage_cursor,
                    &HistoryProjection::WorkLog,
                    None,
                    None,
                    None
                )
                .is_err()
        );
    }
}
