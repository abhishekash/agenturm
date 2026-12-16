//! Portable protocol v1 wire shapes for read-only history receivers.
//!
//! These definitions mirror the broker's `ReaderHistoryRequest`,
//! `ReaderHistoryReply` and `ReadFailure` JSON contract without depending on
//! the Linux broker or `NativeStore`. The Linux compatibility test in
//! `remote_history.rs` keeps both sides on the same wire version.

use agenturm_kernel::retained_history::{
    HistoryProjection, MetricHistoryPage, MetricHistoryQuery, UsageHistoryPage, UsageHistoryQuery,
};
use agenturm_kernel::{
    ExtensionId, ObservationPage, ObservationQuery, ReadIncarnation, ReadSnapshot,
};
use agenturm_store::native_attention::{
    ExecutionClockPage, ExecutionClockQuery, NativeAttentionPage, NativeAttentionQuery,
};
use agenturm_store::request_index_page::{RequestPage, RequestQuery};
use agenturm_store::{
    EvalInventory, EvalInventoryQuery, McpTraceQuery, ResolvedTraceReview, SelectedEvalPage,
    SelectedEvalQuery, SessionPage, SessionQuery, StandaloneTraceQuery, TraceReviewQuery,
    WorkspaceAnchor,
};
use serde::{Deserialize, Serialize};

pub(super) use crate::remote_history::VERSION;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub(super) version: u8,
    pub(super) history_identity: Option<String>,
    pub(super) request: ReaderHistoryRequest,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reply {
    pub(super) version: u8,
    pub(super) history_identity: String,
    pub(super) result: Result<ReaderHistoryReply, ReadFailure>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ReaderHistoryRequest {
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

#[derive(Debug, Deserialize, Serialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum ReaderHistoryReply {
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

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ReadFailure {
    Unauthorized,
    InvalidRequest,
    HistoryReplaced,
    SnapshotReplaced,
    ExpiredSnapshot {
        minimum_snapshot_id: ReadSnapshot,
    },
    TraceScopeTooLarge {
        max_rows: usize,
    },
    EvalTraceNotRetained,
    EvalInventoryTooLarge {
        max_trace_keys: usize,
        max_row_bytes: usize,
    },
    HostHistoryDisabled,
    Unavailable,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum NativeSelection {
    Observations,
    AllWorkers {
        turn_id: String,
    },
    Worker {
        turn_id: String,
        worker_id: Option<String>,
    },
    WorkerScope {
        worker_id: Option<String>,
    },
    LinkedTraces,
    LinkedTurnTraces {
        turn_id: String,
        worker_id: Option<String>,
    },
    Projected {
        projection: HistoryProjection,
        scope: ProjectedHistoryScope,
    },
}

/// A native turn can cover every worker or one exact worker (including main).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ProjectedHistoryScope {
    All,
    Turn {
        turn_id: String,
    },
    Worker {
        turn_id: String,
        worker_id: Option<String>,
    },
}

impl ProjectedHistoryScope {
    pub(super) fn from_filters(
        turn_id: Option<&str>,
        worker_filter: Option<Option<&str>>,
    ) -> Option<Self> {
        match (turn_id, worker_filter) {
            (None, None) => Some(Self::All),
            (Some(turn_id), None) => Some(Self::Turn {
                turn_id: turn_id.into(),
            }),
            (Some(turn_id), Some(worker_id)) => Some(Self::Worker {
                turn_id: turn_id.into(),
                worker_id: worker_id.map(str::to_owned),
            }),
            (None, Some(_)) => None,
        }
    }
}

fn parse_read_binding(binding: &str) -> Option<(&str, Option<ReadIncarnation>)> {
    let (identity, incarnation) = match binding.split_once(':') {
        Some((identity, marker)) => (identity, Some(marker.parse().ok()?)),
        None => (binding, None),
    };
    valid_history_identity(identity).then_some((identity, incarnation))
}

/// Extract the persistent workspace identity from a validated read binding.
pub(super) fn logical_read_identity(binding: &str) -> Option<&str> {
    parse_read_binding(binding).map(|(identity, _)| identity)
}

fn valid_history_identity(identity: &str) -> bool {
    identity.len() == 32
        && identity
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_binding_validation_matches_the_broker_grammar() {
        let identity = "a".repeat(32);
        let incarnation = "b".repeat(32);
        let bound = format!("{identity}:{incarnation}");
        assert_eq!(logical_read_identity(&identity), Some(identity.as_str()));
        assert_eq!(logical_read_identity(&bound), Some(identity.as_str()));
        for invalid in [
            format!("{}:", identity),
            format!("{identity}:{}", "b".repeat(31)),
            format!("{identity}:{}", "b".repeat(33)),
            identity.to_ascii_uppercase(),
            format!("{}:extra", "a".repeat(31)),
            "a".repeat(31),
            "a".repeat(33),
            String::new(),
        ] {
            assert!(logical_read_identity(&invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn wire_frame_preserves_v1_tags_and_rejects_unknown_fields() {
        let request = Request {
            version: VERSION,
            history_identity: None,
            request: ReaderHistoryRequest::Identity,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"version":1,"history_identity":null,"request":{"op":"identity"}})
        );
        let reply = Reply {
            version: VERSION,
            history_identity: "a".repeat(32),
            result: Err(ReadFailure::HostHistoryDisabled),
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({
                "version":1,
                "history_identity":"a".repeat(32),
                "result":{"Err":{"code":"host_history_disabled"}}
            })
        );
        for extra in [
            serde_json::json!({"version":1,"history_identity":null,"request":{"op":"identity"},"extra":true}),
            serde_json::json!({"version":1,"history_identity":null,"request":{"op":"unknown"}}),
        ] {
            assert!(serde_json::from_value::<Request>(extra).is_err());
        }
    }
}
