//! MCP calls view model shared with the Operations/MCP table.
//!
//! Calls are grouped by server and operation while inventory, search and
//! linked traces stay separate concerns. A trace jump is offered only when
//! the retained call event link is exact; a foreign session never leaks into
//! an empty session view. The core model lives in `operation_table` so the
//! existing table and tests exercise it directly.

#[allow(unused_imports)]
pub(crate) use crate::operation_table::{
    McpCallEntry, McpCallGroup, McpCalls, McpScope, McpServerSummary,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation_table::{OperationIdentity, OperationRow};

    fn call(
        session: &str,
        server: &str,
        tool: &str,
        result: &str,
        event: Option<&str>,
    ) -> OperationRow {
        OperationRow {
            time: "2026-12-31 14:37:22Z".into(),
            server: Some(server.into()),
            tool: tool.into(),
            result: Some(result.into()),
            latency: Some("12 ms".into()),
            activity: Vec::new(),
            evidence: Vec::new(),
            mcp_event: event.map(|event| ("harness.codex".into(), event.into(), 0)),
            identity: Some(OperationIdentity {
                source_id: "harness.codex".into(),
                session_id: session.into(),
                worker_id: None,
                turn_id: Some("turn-1".into()),
                operation_id: format!("call-{tool}"),
            }),
        }
    }

    #[test]
    fn mcp_module_groups_calls_and_requires_exact_call_link_for_traces() {
        let scope = McpScope {
            source_id: "harness.codex".into(),
            session_id: "session-a".into(),
            worker_id: None,
        };
        let rows = [
            call(
                "session-a",
                "github",
                "search_code",
                "failed",
                Some("event-1"),
            ),
            call("session-a", "github", "search_code", "succeeded", None),
            call(
                "session-b",
                "github",
                "foreign",
                "failed",
                Some("event-other"),
            ),
        ];
        let calls = McpCalls::new(&rows, None, Some(&scope));
        assert_eq!(calls.groups().len(), 1);
        let group = &calls.groups()[0];
        assert_eq!(group.server.as_deref(), Some("github"));
        assert_eq!(group.operation, "search_code");
        assert_eq!(group.calls.len(), 2);
        assert_eq!(group.calls[0].result.as_deref(), Some("failed"));
        assert_eq!(group.calls[0].latency.as_deref(), Some("12 ms"));
        assert!(group.calls[0].exact_call_link().is_some());
        assert!(group.calls[1].exact_call_link().is_none());
        assert!(calls.search("foreign").is_empty());
    }
}
