//! The broker's metadata-only interface for a dedicated reader principal.

use crate::native_admin::Role;
use crate::native_read::{self, ReadFailure};
use crate::native_store::{NativeSelection, verify_read_binding};
use agenturm_kernel::retained_history::{
    MetricHistoryPage, MetricHistoryQuery, UsageHistoryPage, UsageHistoryQuery,
};
use agenturm_kernel::{ExtensionId, ObservationPage, ObservationQuery, ReadSnapshot};
use agenturm_kernel::{ObservationKind, is_host_source};
use agenturm_store::native_attention::{
    ExecutionClockPage, ExecutionClockQuery, NativeAttentionPage, NativeAttentionQuery,
    is_attention_event_id,
};
use agenturm_store::request_index_page::{RequestPage, RequestQuery};
use agenturm_store::{
    EvalInventory, EvalInventoryQuery, McpTraceQuery, ResolvedTraceReview, SelectedEvalPage,
    SelectedEvalQuery, SessionPage, SessionQuery, StandaloneTraceQuery, Store, TraceReviewQuery,
    WorkspaceAnchor, WorkspaceHistory,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReaderHistoryRequest {
    Identity,
    Sessions {
        query: SessionQuery,
    },
    History {
        query: ObservationQuery,
        selection: NativeSelection,
    },
    HostInventory {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot_id: Option<ReadSnapshot>,
    },
    HostHistory {
        query: ObservationQuery,
    },
    TraceReview {
        query: TraceReviewQuery,
    },
    StandaloneTrace {
        query: StandaloneTraceQuery,
    },
    McpTraces {
        query: McpTraceQuery,
    },
    MetricHistory {
        query: MetricHistoryQuery,
    },
    UsageHistory {
        query: UsageHistoryQuery,
    },
    NativeAttention {
        query: NativeAttentionQuery,
    },
    PendingRequests {
        query: RequestQuery,
    },
    ExecutionClocks {
        query: ExecutionClockQuery,
    },
    SelectedEvals {
        source_id: ExtensionId,
        query: SelectedEvalQuery,
    },
    EvalInventory {
        query: EvalInventoryQuery,
    },
    CheckAnchor {
        anchor: WorkspaceAnchor,
    },
    CheckEvent {
        anchor: WorkspaceAnchor,
        event_id: String,
        revision: u32,
    },
}

impl ReaderHistoryRequest {
    pub fn is_host_read(&self) -> bool {
        matches!(self, Self::HostInventory { .. } | Self::HostHistory { .. })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ReaderHistoryReply {
    Identity(String),
    Sessions(SessionPage),
    History(ObservationPage),
    HostHistory(ObservationPage),
    HostInventory(ObservationPage),
    TraceReview(Option<ResolvedTraceReview>),
    StandaloneTrace(ObservationPage),
    McpTraces(Option<ObservationPage>),
    MetricHistory(MetricHistoryPage),
    UsageHistory(Box<UsageHistoryPage>),
    NativeAttention(NativeAttentionPage),
    PendingRequests(Option<RequestPage>),
    ExecutionClocks(ExecutionClockPage),
    SelectedEvals(Option<SelectedEvalPage>),
    EvalInventory(EvalInventory),
    Contains(bool),
}

pub(crate) fn dispatch(
    store: &Store,
    allowed: &BTreeSet<ExtensionId>,
    role: Role,
    expected_identity: Option<&str>,
    request: ReaderHistoryRequest,
) -> Result<ReaderHistoryReply, ReadFailure> {
    if !role.allows(Role::Reader) {
        return Err(ReadFailure::Unauthorized);
    }
    match expected_identity {
        Some(expected) => verify_read_binding(store, expected)?,
        None if !matches!(request, ReaderHistoryRequest::Identity) => {
            return Err(ReadFailure::InvalidRequest);
        }
        None => {}
    }
    let host_history = request.is_host_read();
    let allowed = &allowed
        .iter()
        .filter(|source| is_host_source(source.as_str()) == host_history)
        .cloned()
        .collect();
    match request {
        ReaderHistoryRequest::Identity => store
            .history_identity()
            .map(ReaderHistoryReply::Identity)
            .map_err(|_| ReadFailure::Unavailable),
        ReaderHistoryRequest::Sessions { query } => {
            native_read::query_sessions(store, allowed, &query).map(ReaderHistoryReply::Sessions)
        }
        ReaderHistoryRequest::History { query, selection } => {
            native_read::query_history(store, allowed, &query, selection.as_history())
                .and_then(|page| {
                    if page
                        .observations
                        .iter()
                        .any(|row| matches!(row.kind, ObservationKind::HostSample(_)))
                    {
                        return Err(ReadFailure::Unavailable);
                    }
                    Ok(page)
                })
                .map(ReaderHistoryReply::History)
        }
        ReaderHistoryRequest::HostInventory { snapshot_id } => {
            native_read::query_host_inventory(store, allowed, snapshot_id)
                .map(ReaderHistoryReply::HostInventory)
        }
        ReaderHistoryRequest::HostHistory { query } => {
            native_read::query_host_history(store, allowed, &query)
                .map(ReaderHistoryReply::HostHistory)
        }
        ReaderHistoryRequest::TraceReview { query } => {
            native_read::review_trace_turn(store, allowed, query)
                .map(ReaderHistoryReply::TraceReview)
        }
        ReaderHistoryRequest::StandaloneTrace { query } => {
            native_read::query_standalone_trace(store, allowed, query)
                .map(ReaderHistoryReply::StandaloneTrace)
        }
        ReaderHistoryRequest::McpTraces { query } => {
            native_read::query_mcp_traces(store, allowed, query).map(ReaderHistoryReply::McpTraces)
        }
        ReaderHistoryRequest::MetricHistory { query } => {
            native_read::query_metric_history(store, allowed, &query)
                .map(ReaderHistoryReply::MetricHistory)
        }
        ReaderHistoryRequest::UsageHistory { query } => {
            native_read::query_usage_history(store, allowed, &query)
                .map(Box::new)
                .map(ReaderHistoryReply::UsageHistory)
        }
        ReaderHistoryRequest::NativeAttention { query } => {
            native_read::query_native_attention(store, allowed, &query)
                .map(ReaderHistoryReply::NativeAttention)
        }
        ReaderHistoryRequest::PendingRequests { query } => {
            native_read::query_pending_requests(store, allowed, &query)
                .map(ReaderHistoryReply::PendingRequests)
        }
        ReaderHistoryRequest::ExecutionClocks { query } => {
            native_read::query_execution_clocks(store, allowed, &query)
                .map(ReaderHistoryReply::ExecutionClocks)
        }
        ReaderHistoryRequest::SelectedEvals { source_id, query } => {
            native_read::query_selected_evals(store, allowed, &source_id, &query)
                .map(ReaderHistoryReply::SelectedEvals)
        }
        ReaderHistoryRequest::EvalInventory { query } => {
            native_read::query_eval_inventory(store, allowed, &query)
                .map(ReaderHistoryReply::EvalInventory)
        }
        ReaderHistoryRequest::CheckAnchor { anchor } => {
            allow_anchor(allowed, &anchor)?;
            store
                .contains_anchor(&anchor)
                .map(ReaderHistoryReply::Contains)
                .map_err(|_| ReadFailure::Unavailable)
        }
        ReaderHistoryRequest::CheckEvent {
            anchor,
            event_id,
            revision,
        } => {
            allow_anchor(allowed, &anchor)?;
            if is_attention_event_id(&event_id) {
                return store
                    .contains_native_attention_event(&anchor, &event_id, revision, Some(allowed))
                    .map(ReaderHistoryReply::Contains)
                    .map_err(|_| ReadFailure::Unavailable);
            }
            store
                .contains_event(&anchor, &event_id, revision)
                .map(ReaderHistoryReply::Contains)
                .map_err(|_| ReadFailure::Unavailable)
        }
    }
}

fn allow_anchor(
    allowed: &BTreeSet<ExtensionId>,
    anchor: &WorkspaceAnchor,
) -> Result<(), ReadFailure> {
    if allowed.contains(&anchor.harness_id) {
        Ok(())
    } else {
        Err(ReadFailure::Unauthorized)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ReadSnapshot;
    use agenturm_kernel::retained_history::{
        HistoryProjection, MetricSeriesKey, MetricSeriesPosition,
    };

    #[test]
    fn pending_requests_require_reader_binding_and_both_bridge_sources() {
        use agenturm_kernel::{Observation, ObservationIdentity, ObservationStore};
        use agenturm_store::native_attention::{
            NativeAttentionCapture, NativeAttentionKind, NativeAttentionScope,
        };

        let mut store = Store::open(":memory:").unwrap();
        let identity = store.history_identity().unwrap();
        let binding = match store.read_incarnation().unwrap() {
            Some(marker) => format!("{identity}:{marker}"),
            None => identity,
        };
        let collector = ExtensionId::parse("otlp.attention").unwrap();
        let target = ExtensionId::parse("harness.native").unwrap();
        let mut anchor = ObservationIdentity::session("session");
        anchor.turn_id = Some("turn".into());
        ObservationStore::commit(
            &mut store,
            target.as_str(),
            None,
            "checkpoint",
            &[Observation {
                harness_id: target.clone(),
                event_id: "anchor".into(),
                revision: 0,
                identity: anchor,
                observed_at_unix_ns: 3,
                kind: ObservationKind::Activity {
                    category: "tool".into(),
                },
            }],
        )
        .unwrap();
        let receipt = store
            .admit_native_attention(
                &collector,
                &NativeAttentionCapture {
                    history_binding: binding.clone(),
                    scope: NativeAttentionScope {
                        source_id: target.as_str().into(),
                        session_id: "session".into(),
                        turn_id: "turn".into(),
                        worker_id: None,
                    },
                    sender_id: "1".repeat(32),
                    event_id: "native-event".into(),
                    sequence: 1,
                    kind: NativeAttentionKind::ApprovalRequested,
                    request_id: Some("native-request".into()),
                    source_time_unix_ns: Some(0),
                },
                None,
            )
            .unwrap();
        let request = |source_id| ReaderHistoryRequest::PendingRequests {
            query: RequestQuery {
                source_id,
                session_id: None,
                snapshot_id: None,
                after: None,
                limit: 10,
            },
        };
        let both = BTreeSet::from([target.clone(), collector.clone()]);
        for (role, expected, error) in [
            (
                Role::Collector,
                Some(binding.as_str()),
                ReadFailure::Unauthorized,
            ),
            (Role::Reader, None, ReadFailure::InvalidRequest),
            (
                Role::Reader,
                Some("bad-binding"),
                ReadFailure::InvalidRequest,
            ),
        ] {
            assert_eq!(
                dispatch(&store, &both, role, expected, request(None)).unwrap_err(),
                error
            );
        }
        assert!(matches!(
            dispatch(&store, &both, Role::Reader, Some(&binding), request(Some(target.clone()))),
            Ok(ReaderHistoryReply::PendingRequests(Some(page)))
                if page.pending.len() == 1 && page.pending[0].event_id == receipt.event_id
        ));
        for only in [collector.clone(), target.clone()] {
            assert!(matches!(
                dispatch(&store, &BTreeSet::from([only]), Role::Reader, Some(&binding), request(None)),
                Ok(ReaderHistoryReply::PendingRequests(Some(page))) if page.pending.is_empty()
            ));
        }
        assert_eq!(
            dispatch(
                &store,
                &BTreeSet::from([collector]),
                Role::Reader,
                Some(&binding),
                request(Some(target))
            )
            .unwrap_err(),
            ReadFailure::Unauthorized,
        );
    }

    #[test]
    fn typed_history_reads_require_reader_role_current_binding_and_allowed_sources() {
        use crate::native_store::{NativeOperation, NativeReply};
        let directory = crate::unix::test_support::temp_root("typed-reader");
        let mut store = Store::open_collector(directory.join("history.sqlite")).unwrap();
        let identity = store.ensure_history_identity().unwrap();
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let native = ExtensionId::parse("harness.codex.fixture").unwrap();
        let denied = ExtensionId::parse("otlp.denied").unwrap();
        let allowed = BTreeSet::from([source.clone(), native.clone()]);
        let snapshot = store
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id;
        let mcp = |source_id| ReaderHistoryRequest::McpTraces {
            query: McpTraceQuery {
                source_id,
                event_id: "call-fixture".into(),
                revision: 0,
                snapshot_id: snapshot,
                limit: 1,
                before: None,
            },
        };
        let projected = |source_id: &ExtensionId| ReaderHistoryRequest::History {
            query: ObservationQuery {
                harness_id: Some(source_id.as_str().into()),
                session_id: Some("recorded-session".into()),
                snapshot_id: Some(snapshot),
                ..ObservationQuery::latest(1)
            },
            selection: NativeSelection::Projected {
                projection: HistoryProjection::Mcp {
                    query: Some("TOOLS/CALL".into()),
                },
                scope: crate::ProjectedHistoryScope::Worker {
                    turn_id: "recorded-turn".into(),
                    worker_id: None,
                },
            },
        };
        let metrics = |source_id, snapshot_id, after| ReaderHistoryRequest::MetricHistory {
            query: MetricHistoryQuery::Series {
                source_id,
                snapshot_id,
                limit: 1,
                after,
                search: None,
            },
        };
        let usage = |source_id| ReaderHistoryRequest::UsageHistory {
            query: UsageHistoryQuery {
                source_id,
                session_id: None,
                snapshot_id: Some(snapshot),
                end_unix_ns: 7 * 86_400_000_000_000,
            },
        };
        let attention = |source_id| ReaderHistoryRequest::NativeAttention {
            query: NativeAttentionQuery {
                source_id,
                session_id: None,
                snapshot_id: Some(snapshot),
                limit: 1,
                include_receiver_clock: false,
            },
        };
        let trace = |source_id, snapshot_id| ReaderHistoryRequest::StandaloneTrace {
            query: StandaloneTraceQuery {
                source_id,
                session_id: "telemetry-session".into(),
                trace_id: "1".repeat(32),
                worker_id: None,
                snapshot_id,
                before: None,
                limit: 1,
            },
        };
        let dispatch_reader =
            |request| dispatch(&store, &allowed, Role::Reader, Some(&identity), request);
        assert!(matches!(
            dispatch_reader(mcp(native.clone())),
            Ok(ReaderHistoryReply::McpTraces(None))
        ));
        let wire = serde_json::to_string(&projected(&native)).unwrap();
        assert!(
            matches!(dispatch_reader(serde_json::from_str(&wire).unwrap()),
                Ok(ReaderHistoryReply::History(page)) if page.snapshot_id == snapshot && page.observations.is_empty()
            )
        );
        assert!(
            matches!(dispatch_reader(metrics(Some(source.clone()), Some(snapshot), None)),
            Ok(ReaderHistoryReply::MetricHistory(MetricHistoryPage::Series { snapshot_id, rows, .. })) if snapshot_id == snapshot && rows.is_empty())
        );
        assert!(matches!(dispatch_reader(usage(Some(native.clone()))),
            Ok(ReaderHistoryReply::UsageHistory(page)) if page.snapshot_id == snapshot && page.days.len() == 7));
        assert!(
            matches!(dispatch_reader(trace(source.clone(), Some(snapshot))),
            Ok(ReaderHistoryReply::StandaloneTrace(page)) if page.snapshot_id == snapshot && page.observations.is_empty())
        );

        assert!(matches!(dispatch_reader(attention(Some(native.clone()))),
            Ok(ReaderHistoryReply::NativeAttention(page)) if page.snapshot_id == snapshot && page.pending.is_empty() && page.receiver_time_unix_ns.is_none()));
        let clock = || ReaderHistoryRequest::NativeAttention {
            query: NativeAttentionQuery {
                source_id: Some(native.clone()),
                session_id: None,
                snapshot_id: None,
                limit: 1,
                include_receiver_clock: true,
            },
        };
        assert!(matches!(dispatch_reader(clock()),
            Ok(ReaderHistoryReply::NativeAttention(page)) if page.snapshot_id == snapshot && page.receiver_time_unix_ns.is_some_and(|time| time > 0)));

        let outside_cursor = MetricSeriesPosition {
            series: MetricSeriesKey {
                source_id: denied.clone(),
                series_id: "1".repeat(64),
            },
            snapshot_id: snapshot,
            source_filter: None,
            search: None,
        };
        for request in [
            mcp(denied.clone()),
            projected(&denied),
            metrics(Some(denied.clone()), Some(snapshot), None),
            metrics(None, Some(snapshot), Some(outside_cursor)),
            usage(Some(denied.clone())),
            attention(Some(denied.clone())),
            trace(denied, Some(snapshot)),
        ] {
            assert!(matches!(
                dispatch_reader(request),
                Err(ReadFailure::Unauthorized)
            ));
        }
        for request in [
            mcp(native.clone()),
            metrics(None, Some(snapshot), None),
            usage(None),
            attention(None),
            clock(),
            trace(source.clone(), Some(snapshot)),
        ] {
            assert!(matches!(
                dispatch(&store, &allowed, Role::Collector, Some(&identity), request),
                Err(ReadFailure::Unauthorized)
            ));
        }
        let replaced =
            ReadSnapshot::new(snapshot.watermark(), Some("1".repeat(32).parse().unwrap()));
        assert!(matches!(
            dispatch_reader(metrics(None, Some(replaced), None)),
            Err(ReadFailure::SnapshotReplaced)
        ));
        assert!(matches!(
            dispatch_reader(trace(source.clone(), Some(replaced))),
            Err(ReadFailure::SnapshotReplaced)
        ));
        let other = if identity == "0".repeat(32) {
            "1".repeat(32)
        } else {
            "0".repeat(32)
        };
        assert!(matches!(
            dispatch(&store, &allowed, Role::Reader, Some(&other), usage(None)),
            Err(ReadFailure::HistoryReplaced)
        ));
        assert!(matches!(
            dispatch(&store, &allowed, Role::Reader, None, mcp(native)),
            Err(ReadFailure::InvalidRequest)
        ));

        let ReaderHistoryRequest::MetricHistory { query } = metrics(None, Some(snapshot), None)
        else {
            unreachable!();
        };
        let direct = || NativeOperation::QueryMetricHistory {
            query: query.clone(),
            expected_history_identity: identity.clone(),
        };
        assert!(matches!(
            crate::native_store::dispatch(&mut store, &allowed, Role::Reader, direct(), None, None),
            NativeReply::MetricHistory(Ok(MetricHistoryPage::Series { .. }))
        ));
        assert!(matches!(
            crate::native_store::dispatch(
                &mut store,
                &allowed,
                Role::Maintenance,
                direct(),
                None,
                None
            ),
            NativeReply::MetricHistory(Err(ReadFailure::Unauthorized))
        ));
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn host_reads_require_host_grant_reader_role_and_current_binding() {
        use crate::native_store::NativeSelection;
        use agenturm_kernel::{
            HostProcess, HostRuntime, HostSample, Observation, ObservationIdentity,
            ObservationKind, ObservationStore,
        };
        const BOOT_ID: &str = "12345678-1234-1234-1234-123456789abc";
        const HOSTNAME: &str = "privacy-host";
        const CWD_BASENAME: &str = "privacy-project";
        let mut store = Store::open(":memory:").unwrap();
        let identity = store.history_identity().unwrap();
        let binding = match store.read_incarnation().unwrap() {
            Some(marker) => format!("{identity}:{marker}"),
            None => identity,
        };
        let host = ExtensionId::parse("host.privacy").unwrap();
        let native = ExtensionId::parse("harness.codex.fixture").unwrap();
        let sample = HostSample {
            boot_id: BOOT_ID.into(),
            hostname: Some(HOSTNAME.into()),
            platform: None,
            clock_ticks_per_second: None,
            cpu: None,
            load_1m_milli: None,
            load_5m_milli: None,
            load_15m_milli: None,
            memory_total_bytes: None,
            memory_available_bytes: None,
            disk_free_bytes: None,
            disk_total_bytes: None,
            processes: vec![HostProcess {
                pid: 42,
                parent_pid: Some(1),
                start_ticks: 10,
                runtime: HostRuntime::Codex,
                state: None,
                resident_bytes: Some(4096),
                user_ticks: None,
                system_ticks: None,
                working_directory_name: Some(CWD_BASENAME.into()),
            }],
            processes_partial: false,
        };
        assert!(sample.is_valid());
        ObservationStore::commit(
            &mut store,
            host.as_str(),
            None,
            "host-sample-1",
            &[Observation {
                harness_id: host.clone(),
                event_id: "host-sample-1".into(),
                revision: 0,
                identity: ObservationIdentity::source(),
                observed_at_unix_ns: 10,
                kind: ObservationKind::HostSample(sample),
            }],
        )
        .unwrap();

        let allowed = BTreeSet::from([host.clone(), native.clone()]);
        let ordinary = dispatch(
            &store,
            &allowed,
            Role::Reader,
            Some(&binding),
            ReaderHistoryRequest::History {
                query: ObservationQuery::latest(10),
                selection: NativeSelection::Observations,
            },
        )
        .unwrap();
        assert!(matches!(
            &ordinary,
            ReaderHistoryReply::History(page) if page.observations.is_empty()
        ));
        let wire = serde_json::to_string(&ordinary).unwrap();
        for sensitive in [BOOT_ID, HOSTNAME, CWD_BASENAME] {
            assert!(
                !wire.contains(sensitive),
                "ordinary history leaked {sensitive}"
            );
        }

        let unhosted = dispatch(
            &store,
            &BTreeSet::from([native.clone()]),
            Role::Reader,
            Some(&binding),
            ReaderHistoryRequest::HostHistory {
                query: ObservationQuery::latest(10),
            },
        )
        .unwrap();
        assert!(matches!(
            &unhosted,
            ReaderHistoryReply::HostHistory(page) if page.observations.is_empty()
        ));
        let wire = serde_json::to_string(&unhosted).unwrap();
        for sensitive in [BOOT_ID, HOSTNAME, CWD_BASENAME] {
            assert!(
                !wire.contains(sensitive),
                "ungranted host history leaked {sensitive}"
            );
        }

        let explicit = dispatch(
            &store,
            &allowed,
            Role::Reader,
            Some(&binding),
            ReaderHistoryRequest::HostHistory {
                query: ObservationQuery::latest(10),
            },
        )
        .unwrap();
        let ReaderHistoryReply::HostHistory(page) = explicit else {
            panic!("expected host history page");
        };
        assert_eq!(page.observations.len(), 1);
        let ObservationKind::HostSample(recorded) = &page.observations[0].kind else {
            panic!("expected host sample");
        };
        assert_eq!(recorded.hostname.as_deref(), Some(HOSTNAME));
        assert_eq!(
            recorded.processes[0].working_directory_name.as_deref(),
            Some(CWD_BASENAME)
        );

        let host_query = ObservationQuery {
            harness_id: Some(host.as_str().into()),
            ..ObservationQuery::latest(10)
        };
        assert_eq!(
            dispatch(
                &store,
                &BTreeSet::from([native.clone()]),
                Role::Reader,
                Some(&binding),
                ReaderHistoryRequest::HostHistory {
                    query: host_query.clone(),
                },
            )
            .unwrap_err(),
            ReadFailure::Unauthorized
        );
        assert_eq!(
            dispatch(
                &store,
                &allowed,
                Role::Reader,
                Some(&binding),
                ReaderHistoryRequest::HostHistory {
                    query: ObservationQuery {
                        harness_id: Some(native.as_str().into()),
                        ..ObservationQuery::latest(10)
                    },
                },
            )
            .unwrap_err(),
            ReadFailure::Unauthorized
        );
        assert_eq!(
            dispatch(
                &store,
                &allowed,
                Role::Collector,
                Some(&binding),
                ReaderHistoryRequest::HostHistory {
                    query: host_query.clone(),
                },
            )
            .unwrap_err(),
            ReadFailure::Unauthorized
        );
        assert_eq!(
            dispatch(
                &store,
                &allowed,
                Role::Reader,
                None,
                ReaderHistoryRequest::HostHistory {
                    query: host_query.clone(),
                },
            )
            .unwrap_err(),
            ReadFailure::InvalidRequest
        );
        let other = if binding == "0".repeat(32) {
            "1".repeat(32)
        } else {
            "0".repeat(32)
        };
        assert_eq!(
            dispatch(
                &store,
                &allowed,
                Role::Reader,
                Some(&other),
                ReaderHistoryRequest::HostHistory { query: host_query },
            )
            .unwrap_err(),
            ReadFailure::HistoryReplaced
        );
    }

    #[test]
    fn gateway_does_not_accept_collector_or_administrative_principals() {
        let store = Store::open(":memory:").unwrap();
        for role in [Role::Collector, Role::GrantAdministrator, Role::Maintenance] {
            assert!(matches!(
                dispatch(
                    &store,
                    &BTreeSet::new(),
                    role,
                    None,
                    ReaderHistoryRequest::Identity
                ),
                Err(ReadFailure::Unauthorized)
            ));
        }
    }
}
