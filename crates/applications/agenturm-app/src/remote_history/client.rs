//! Attach the existing cockpit and attention workflow to bounded metadata reads.

use super::{
    Reply, Request, VERSION, http, loopback_address, parse_address_and_optional_token,
    parse_address_and_token,
};
use crate::trace_receiver::ProducerToken;
use crate::{AgenturmApp, HistoryReader, cockpit_startup, cockpit_workflows, workspace_response};
use agenturm_kernel::retained_history::{
    MetricHistoryPage, MetricHistoryQuery, UsageHistoryPage, UsageHistoryQuery,
};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationPage, ObservationQuery, ObservationStore, StoreCommit,
};
use agenturm_storage_service::native_read::ReadFailure;
use agenturm_storage_service::{
    NativeSelection, ReaderHistoryReply, ReaderHistoryRequest, logical_read_identity,
};
use agenturm_store::request_index_page::{RequestPage, RequestQuery};
use agenturm_store::{
    McpTraceQuery, ResolvedTraceReview, SessionPage, SessionQuery, StandaloneTraceQuery,
    TraceReviewQuery, WorkspaceAnchor, WorkspaceHistory, WorkspaceLedger,
};
use agenturm_ui::{WorkCommand, WorkspaceRequest};
use sha2::{Digest, Sha256};
use std::io::BufReader;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Instant;

const ATTACH_USAGE: &str = "agenturm cockpit --endpoint http://<loopback-IP:port> --token-file <path> [--route-file <path> [--save-route]] [--forget-route] [--receiver-protocol python-v0.2.8]";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteHistoryOptions {
    endpoint: SocketAddr,
    token_file: Option<PathBuf>,
    route_file: Option<PathBuf>,
    save_route: bool,
    forget_route: bool,
    python_receiver: bool,
}

impl RemoteHistoryOptions {
    pub(crate) fn is_python(&self) -> bool {
        self.python_receiver
    }
    pub(crate) fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }
    pub(super) fn token_file(&self) -> Option<&Path> {
        self.token_file.as_deref()
    }
    pub(super) fn route_file(&self) -> Option<&Path> {
        self.route_file.as_deref()
    }
    pub(super) fn save_route(&self) -> bool {
        self.save_route
    }
    pub(super) fn forget_route(&self) -> bool {
        self.forget_route
    }
}

pub(crate) fn parse(args: &[String]) -> Result<RemoteHistoryOptions, String> {
    let mut python_receiver = false;
    let mut route_file = None;
    let mut save_route = false;
    let mut forget_route = false;
    let mut native_args = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--save-route" if !save_route => {
                save_route = true;
                index += 1;
            }
            "--forget-route" if !forget_route => {
                forget_route = true;
                index += 1;
            }
            "--receiver-protocol" | "--route-file" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(ATTACH_USAGE.into());
                };
                if args[index] == "--receiver-protocol" {
                    if python_receiver || value != super::legacy::PROTOCOL {
                        return Err(ATTACH_USAGE.into());
                    }
                    python_receiver = true;
                } else {
                    if route_file.is_some() {
                        return Err(ATTACH_USAGE.into());
                    }
                    route_file = Some(PathBuf::from(value));
                }
                index += 2;
            }
            _ => {
                if args.get(index + 1).is_none() {
                    return Err(ATTACH_USAGE.into());
                }
                native_args.extend_from_slice(&args[index..index + 2]);
                index += 2;
            }
        }
    }
    if python_receiver && (route_file.is_some() || save_route || forget_route) {
        return Err("Host routes require the native receiver protocol".into());
    }
    if (save_route && (route_file.is_none() || forget_route))
        || (forget_route && route_file.is_some())
    {
        return Err(ATTACH_USAGE.into());
    }
    let (address, token_file) = if forget_route {
        parse_address_and_optional_token(&native_args, "--endpoint", ATTACH_USAGE)?
    } else {
        let (address, token_file) =
            parse_address_and_token(&native_args, "--endpoint", ATTACH_USAGE)?;
        (address, Some(token_file))
    };
    let address = address
        .strip_prefix("http://")
        .ok_or("History attach expects a loopback HTTP endpoint")?;
    let endpoint = loopback_address(address.strip_suffix('/').unwrap_or(address), false)?;
    Ok(RemoteHistoryOptions {
        endpoint,
        token_file,
        route_file,
        save_route,
        forget_route,
        python_receiver,
    })
}

pub fn execute_remote_cockpit(options: &RemoteHistoryOptions) -> Result<(), String> {
    if options.is_python() {
        if options.route_file.is_some() {
            return Err("Host routes require the native receiver protocol".into());
        }
        return super::legacy::cockpit(options);
    }
    if options.forget_route() {
        crate::workflow_route::forget_saved_route(options.endpoint())?;
        println!("Removed the saved terminal route for this endpoint.");
        return Ok(());
    }
    let (store, marker) = open_workspace(options)?;
    let explicit_route = options
        .route_file()
        .map(crate::workflow_route::load_route_file)
        .transpose()?;
    if options.save_route() {
        let route = explicit_route
            .as_deref()
            .ok_or_else(|| "--save-route requires --route-file".to_owned())?;
        crate::workflow_route::save_route(store.endpoint, &store.identity, route)?;
    }
    // Keep validating saved configuration, but transport authentication does
    // not establish the receiver's exact source-to-plugin binding.
    if explicit_route.is_none() {
        crate::workflow_route::load_saved_route(store.endpoint, &store.identity)?;
    }
    let mut app = AgenturmApp::default_composition();
    let ui_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let loader_stop = std::sync::Arc::clone(&ui_stop);
    agenturm_ui::run_workspace_with_stop(move |request| {
        match &request {
            WorkspaceRequest::Work(command) if cockpit_workflows::is_prompt_command(command) => {
                return Err("This receiver supplies metadata only. Use a local or broker content reader for protected evidence.".into());
            }
            WorkspaceRequest::Work(WorkCommand::Locate(_) | WorkCommand::WorkflowResume(_)) => {
                return Err("This receiver does not verify the selected source's native terminal binding.".into());
            }
            _ => {}
        }
        workspace_response(&mut app, &store, &marker, request, || None, &loader_stop)
    }, ui_stop)
    .map_err(|error| error.to_string())
}

pub(crate) fn open_workspace(
    options: &RemoteHistoryOptions,
) -> Result<(RemoteStore, PathBuf), String> {
    let store = RemoteStore::open(options)?;
    let state = cockpit_startup::state_directory(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )?;
    let encoded = serde_json::to_vec(&("agenturm-http-history/1", store.endpoint, &store.identity))
        .map_err(|_| "Cannot scope the receiver workspace")?;
    let namespace = format!("{:x}", Sha256::digest(encoded));
    let marker = crate::broker_cli::private_workspace_marker(
        &state.join("receivers").join(&namespace),
        &format!("agenturm-http-history/1\n{namespace}\n"),
    )?;
    Ok((store, marker))
}

#[derive(Clone)]
pub(crate) struct RemoteStore {
    endpoint: SocketAddr,
    token: ProducerToken,
    identity: String,
    read_binding: String,
}

impl RemoteStore {
    pub(crate) fn open(options: &RemoteHistoryOptions) -> Result<Self, String> {
        if options.is_python() {
            return Err(
                "Python receivers provide live metadata through their explicit protocol".into(),
            );
        }
        let token_file = options
            .token_file()
            .ok_or_else(|| "History attach requires --token-file".to_owned())?;
        let token = ProducerToken::from_file(token_file)?;
        let reply = exchange(
            options.endpoint,
            &token,
            None,
            ReaderHistoryRequest::Identity,
        )?;
        let ReaderHistoryReply::Identity(identity) = reply.result.map_err(read_error)? else {
            return Err("History receiver sent an unexpected identity response".into());
        };
        if logical_read_identity(&reply.history_identity) != Some(identity.as_str()) {
            return Err("History receiver identity changed".into());
        }
        Ok(Self {
            endpoint: options.endpoint,
            token,
            identity,
            read_binding: reply.history_identity,
        })
    }

    pub(crate) fn read_binding(&self) -> &str {
        &self.read_binding
    }

    pub(crate) fn query_execution_clocks(
        &self,
        query: &agenturm_store::native_attention::ExecutionClockQuery,
    ) -> Result<agenturm_store::native_attention::ExecutionClockPage, String> {
        match self.request(ReaderHistoryRequest::ExecutionClocks {
            query: query.clone(),
        })? {
            ReaderHistoryReply::ExecutionClocks(page) => Ok(page),
            _ => Err("History gateway returned the wrong execution clock reply".into()),
        }
    }

    pub(crate) fn query_native_attention(
        &self,
        query: &agenturm_store::native_attention::NativeAttentionQuery,
    ) -> Result<agenturm_store::native_attention::NativeAttentionPage, String> {
        match self.request(ReaderHistoryRequest::NativeAttention {
            query: query.clone(),
        })? {
            ReaderHistoryReply::NativeAttention(page) => Ok(page),
            _ => Err("History receiver sent an unexpected native attention page".into()),
        }
    }

    fn request(&self, request: ReaderHistoryRequest) -> Result<ReaderHistoryReply, String> {
        let reply = exchange(
            self.endpoint,
            &self.token,
            Some(&self.read_binding),
            request,
        )?;
        reply.result.map_err(read_error)
    }

    fn history(
        &self,
        query: &ObservationQuery,
        selection: NativeSelection,
    ) -> Result<ObservationPage, String> {
        match self.request(ReaderHistoryRequest::History {
            query: query.clone(),
            selection,
        })? {
            ReaderHistoryReply::History(page) => Ok(page),
            _ => Err("History receiver sent an unexpected observation page".into()),
        }
    }

    fn contains(&self, request: ReaderHistoryRequest) -> Result<bool, String> {
        match self.request(request)? {
            ReaderHistoryReply::Contains(value) => Ok(value),
            _ => Err("History receiver sent an unexpected workspace check".into()),
        }
    }
}

fn exchange(
    endpoint: SocketAddr,
    token: &ProducerToken,
    history_identity: Option<&str>,
    request: ReaderHistoryRequest,
) -> Result<Reply, String> {
    exchange_inner(endpoint, token, history_identity, request)?
        .ok_or_else(|| "History receiver rejected the read".into())
}

// Only the optional operation can encounter an old v1 receiver that cannot
// decode it. Typed errors from receivers that recognize it are never fallback.
fn exchange_inner(
    endpoint: SocketAddr,
    token: &ProducerToken,
    history_identity: Option<&str>,
    request: ReaderHistoryRequest,
) -> Result<Option<Reply>, String> {
    let optional = matches!(&request, ReaderHistoryRequest::PendingRequests { .. });
    let body = serde_json::to_vec(&Request {
        version: VERSION,
        history_identity: history_identity.map(str::to_owned),
        request,
    })
    .map_err(|_| "Cannot encode a history request")?;
    if body.len() > http::MAX_REQUEST {
        return Err("History request is too large".into());
    }
    let deadline = Instant::now() + http::IO_BUDGET;
    let stream = TcpStream::connect_timeout(&endpoint, http::IO_BUDGET)
        .map_err(|_| "Cannot connect to the loopback history receiver")?;
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {endpoint}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        http::PATH,
        token.bearer_header(),
        body.len(),
    );
    http::write(&stream, deadline, &head, &body).map_err(|_| "Cannot send the history request")?;
    let mut reader = BufReader::new(&stream);
    let head = http::read_head(&mut reader, deadline, http::MAX_REPLY)
        .map_err(|_| "History receiver sent an invalid or slow response")?;
    match head.start.as_str() {
        "HTTP/1.1 200 OK" => {}
        "HTTP/1.1 400 Bad Request" if optional => {
            const LEGACY_REJECTION: &[u8] = br#"{"error":"400 Bad Request"}"#;
            if head.length != LEGACY_REJECTION.len() {
                return Err("History receiver rejected the read".into());
            }
            let bytes = http::read_body(&mut reader, deadline, head.length)
                .map_err(|_| "History receiver response was incomplete")?;
            if bytes.as_slice() == LEGACY_REJECTION {
                return Ok(None);
            }
            return Err("History receiver rejected the read".into());
        }
        "HTTP/1.1 401 Unauthorized" => {
            return Err("History receiver denied the bearer token".into());
        }
        _ => return Err("History receiver rejected the read".into()),
    }
    let bytes = http::read_body(&mut reader, deadline, head.length)
        .map_err(|_| "History receiver response was incomplete")?;
    let reply: Reply =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid history receiver response")?;
    if reply.version != VERSION || logical_read_identity(&reply.history_identity).is_none() {
        return Err("Incompatible history receiver identity or protocol".into());
    }
    if let Some(binding) = history_identity
        && binding != reply.history_identity
    {
        return Err(read_error(
            if logical_read_identity(binding) == logical_read_identity(&reply.history_identity) {
                ReadFailure::SnapshotReplaced
            } else {
                ReadFailure::HistoryReplaced
            },
        ));
    }
    Ok(Some(reply))
}

fn read_error(error: ReadFailure) -> String {
    match error {
        ReadFailure::Unauthorized => "History scope is outside the receiver grant".into(),
        ReadFailure::InvalidRequest => "History receiver rejected the request parameters".into(),
        ReadFailure::HistoryReplaced => "History receiver identity changed".into(),
        ReadFailure::SnapshotReplaced => {
            "History was restored or replaced. Open a new read.".into()
        }
        ReadFailure::ExpiredSnapshot {
            minimum_snapshot_id,
        } => {
            format!("History snapshot expired. Refresh at snapshot {minimum_snapshot_id} or later.")
        }
        ReadFailure::TraceScopeTooLarge { max_rows } => {
            format!("Trace exceeds the {max_rows}-row retained scope limit")
        }
        ReadFailure::Unavailable => "History receiver is unavailable".into(),
        ReadFailure::EvalTraceNotRetained => "Evaluation trace is no longer retained".into(),
        ReadFailure::EvalInventoryTooLarge {
            max_trace_keys,
            max_row_bytes,
        } => format!(
            "Evaluation inventory exceeds the {max_trace_keys}-key or {max_row_bytes}-byte limit"
        ),
        ReadFailure::HostHistoryDisabled => {
            "Recorded Host history is disabled. The receiver can enable it with --include-host."
                .into()
        }
    }
}

impl ObservationStore for RemoteStore {
    fn source_cursor(&self, _: &str) -> Result<Option<String>, String> {
        Err("History receiver attachment is read-only".into())
    }

    fn load_observations(&self, limit: usize) -> Result<ObservationPage, String> {
        self.query_observations(&ObservationQuery::latest(limit))
    }

    fn query_observations(&self, query: &ObservationQuery) -> Result<ObservationPage, String> {
        self.history(query, NativeSelection::Observations)
    }

    fn query_turn_observations(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
    ) -> Result<ObservationPage, String> {
        self.history(
            query,
            NativeSelection::AllWorkers {
                turn_id: turn_id.into(),
            },
        )
    }

    fn query_worker_turn_observations(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        worker_id: Option<&str>,
    ) -> Result<ObservationPage, String> {
        self.history(
            query,
            NativeSelection::Worker {
                turn_id: turn_id.into(),
                worker_id: worker_id.map(str::to_owned),
            },
        )
    }

    fn query_worker_observations(
        &self,
        query: &ObservationQuery,
        worker_id: Option<&str>,
    ) -> Result<ObservationPage, String> {
        self.history(
            query,
            NativeSelection::WorkerScope {
                worker_id: worker_id.map(str::to_owned),
            },
        )
    }

    fn commit(
        &mut self,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: &[Observation],
    ) -> Result<StoreCommit, String> {
        Err("History receiver attachment is read-only".into())
    }
}

impl HistoryReader for RemoteStore {
    fn query_pending_requests(&self, query: &RequestQuery) -> Result<Option<RequestPage>, String> {
        let reply = exchange_inner(
            self.endpoint,
            &self.token,
            Some(&self.read_binding),
            ReaderHistoryRequest::PendingRequests {
                query: query.clone(),
            },
        )?;
        match reply {
            Some(reply) => match reply.result.map_err(read_error)? {
                ReaderHistoryReply::PendingRequests(page) => Ok(page),
                _ => Err("History receiver sent an unexpected request page".into()),
            },
            None => {
                // Older v1 receivers reject unknown operations before checking the
                // binding. Verify it with a known operation before enabling fallback.
                match self.request(ReaderHistoryRequest::Identity)? {
                    ReaderHistoryReply::Identity(identity) if identity == self.identity => Ok(None),
                    _ => Err("History receiver sent an unexpected identity response".into()),
                }
            }
        }
    }

    fn workspace_history_identity(&self) -> Option<String> {
        Some(self.identity.clone())
    }

    fn query_selected_evals(
        &self,
        source: &ExtensionId,
        query: &agenturm_store::SelectedEvalQuery,
    ) -> Result<Option<agenturm_store::SelectedEvalPage>, String> {
        match self.request(ReaderHistoryRequest::SelectedEvals {
            source_id: source.clone(),
            query: query.clone(),
        })? {
            ReaderHistoryReply::SelectedEvals(page) => Ok(page),
            _ => Err("History receiver sent an unexpected evaluation page".into()),
        }
    }
    fn allows_private_capture(&self) -> bool {
        false
    }

    fn local_host_data(&self) -> bool {
        false
    }

    fn query_host_inventory(&self) -> Result<ObservationPage, String> {
        match self.request(ReaderHistoryRequest::HostInventory { snapshot_id: None })? {
            ReaderHistoryReply::HostInventory(page) => Ok(page),
            _ => Err("History receiver sent an unexpected Host inventory".into()),
        }
    }

    fn query_host_history(&self, query: &ObservationQuery) -> Result<ObservationPage, String> {
        match self.request(ReaderHistoryRequest::HostHistory {
            query: query.clone(),
        })? {
            ReaderHistoryReply::HostHistory(page) => Ok(page),
            _ => Err("History receiver sent an unexpected Host page".into()),
        }
    }

    fn workspace_ledger(&self, marker: &Path) -> Result<WorkspaceLedger, String> {
        WorkspaceLedger::open_with_history(marker, self.clone()).map_err(|error| error.to_string())
    }

    fn query_sessions(&self, query: &SessionQuery) -> Result<SessionPage, String> {
        match self.request(ReaderHistoryRequest::Sessions {
            query: query.clone(),
        })? {
            ReaderHistoryReply::Sessions(page) => Ok(page),
            _ => Err("History receiver sent an unexpected session page".into()),
        }
    }

    fn query_linked_traces(&self, query: &ObservationQuery) -> Result<ObservationPage, String> {
        self.history(query, NativeSelection::LinkedTraces)
    }

    fn query_linked_turn_traces(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        worker_id: Option<&str>,
    ) -> Result<ObservationPage, String> {
        self.history(
            query,
            NativeSelection::LinkedTurnTraces {
                turn_id: turn_id.into(),
                worker_id: worker_id.map(str::to_owned),
            },
        )
    }

    fn review_trace_turn(
        &self,
        query: &TraceReviewQuery,
    ) -> Result<Option<ResolvedTraceReview>, String> {
        match self.request(ReaderHistoryRequest::TraceReview {
            query: query.clone(),
        })? {
            ReaderHistoryReply::TraceReview(page) => Ok(page),
            _ => Err("History receiver sent an unexpected trace Review page".into()),
        }
    }

    fn query_execution_clocks(
        &self,
        query: &agenturm_store::native_attention::ExecutionClockQuery,
    ) -> Result<agenturm_store::native_attention::ExecutionClockPage, String> {
        RemoteStore::query_execution_clocks(self, query)
    }
    fn query_native_attention(
        &self,
        query: &agenturm_store::native_attention::NativeAttentionQuery,
    ) -> Result<agenturm_store::native_attention::NativeAttentionPage, String> {
        RemoteStore::query_native_attention(self, query)
    }
    fn query_standalone_trace(
        &self,
        query: &StandaloneTraceQuery,
    ) -> Result<ObservationPage, String> {
        match self.request(ReaderHistoryRequest::StandaloneTrace {
            query: query.clone(),
        })? {
            ReaderHistoryReply::StandaloneTrace(page) => Ok(page),
            _ => Err("History receiver sent an unexpected standalone trace page".into()),
        }
    }

    fn query_projected_history(
        &self,
        query: &ObservationQuery,
        projection: &agenturm_kernel::retained_history::HistoryProjection,
        turn: Option<&str>,
        worker: Option<Option<&str>>,
    ) -> Result<agenturm_kernel::ObservationPage, String> {
        let scope = agenturm_storage_service::ProjectedHistoryScope::from_filters(turn, worker)
            .ok_or("A worker projection requires a turn")?;
        self.history(
            query,
            NativeSelection::Projected {
                projection: projection.clone(),
                scope,
            },
        )
    }

    fn query_mcp_traces(&self, query: &McpTraceQuery) -> Result<Option<ObservationPage>, String> {
        match self.request(ReaderHistoryRequest::McpTraces {
            query: query.clone(),
        })? {
            ReaderHistoryReply::McpTraces(page) => Ok(page),
            _ => Err("History receiver sent an unexpected MCP trace page".into()),
        }
    }

    fn query_metric_history(
        &self,
        query: &MetricHistoryQuery,
    ) -> Result<MetricHistoryPage, String> {
        match self.request(ReaderHistoryRequest::MetricHistory {
            query: query.clone(),
        })? {
            ReaderHistoryReply::MetricHistory(page) => Ok(page),
            _ => Err("History receiver sent an unexpected metric page".into()),
        }
    }

    fn query_usage_history(&self, query: &UsageHistoryQuery) -> Result<UsageHistoryPage, String> {
        match self.request(ReaderHistoryRequest::UsageHistory {
            query: query.clone(),
        })? {
            ReaderHistoryReply::UsageHistory(page) => Ok(*page),
            _ => Err("History receiver sent an unexpected usage history page".into()),
        }
    }
}

impl WorkspaceHistory for RemoteStore {
    fn contains_anchor(&self, anchor: &WorkspaceAnchor) -> Result<bool, String> {
        self.contains(ReaderHistoryRequest::CheckAnchor {
            anchor: anchor.clone(),
        })
    }

    fn contains_event(
        &self,
        anchor: &WorkspaceAnchor,
        event_id: &str,
        revision: u32,
    ) -> Result<bool, String> {
        self.contains(ReaderHistoryRequest::CheckEvent {
            anchor: anchor.clone(),
            event_id: event_id.into(),
            revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn pending_request_fallback_requires_a_verified_binding() {
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;

        let root =
            std::env::temp_dir().join(format!("agenturm-request-reader-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("token");
        std::fs::write(&path, "1".repeat(64)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let token = ProducerToken::from_file(&path).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let identity = "a".repeat(32);
        let binding = format!("{identity}:{}", "b".repeat(32));
        let stale = format!("{identity}:{}", "c".repeat(32));
        let json_reply = |history_identity: &str, result| {
            serde_json::to_string(&Reply {
                version: VERSION,
                history_identity: history_identity.into(),
                result,
            })
            .unwrap()
        };
        let query = RequestQuery {
            source_id: None,
            session_id: None,
            snapshot_id: None,
            after: None,
            limit: 1,
        };
        let unsupported = (
            "400 Bad Request",
            r#"{"error":"400 Bad Request"}"#.to_owned(),
        );
        let page = RequestPage {
            pending: Vec::new(),
            snapshot_id: Default::default(),
            next: None,
            partial: true,
        };
        for (replies, expected) in [
            (
                vec![
                    unsupported.clone(),
                    (
                        "200 OK",
                        json_reply(&binding, Ok(ReaderHistoryReply::Identity(identity.clone()))),
                    ),
                ],
                Ok(None),
            ),
            (
                vec![
                    unsupported,
                    (
                        "200 OK",
                        json_reply(&stale, Err(ReadFailure::SnapshotReplaced)),
                    ),
                ],
                Err(read_error(ReadFailure::SnapshotReplaced)),
            ),
            (
                vec![(
                    "200 OK",
                    json_reply(&binding, Err(ReadFailure::Unauthorized)),
                )],
                Err(read_error(ReadFailure::Unauthorized)),
            ),
            (
                vec![(
                    "200 OK",
                    json_reply(&binding, Err(ReadFailure::InvalidRequest)),
                )],
                Err(read_error(ReadFailure::InvalidRequest)),
            ),
            (
                vec![(
                    "200 OK",
                    json_reply(&binding, Ok(ReaderHistoryReply::PendingRequests(None))),
                )],
                Ok(None),
            ),
            (
                vec![(
                    "200 OK",
                    json_reply(
                        &binding,
                        Ok(ReaderHistoryReply::PendingRequests(Some(page.clone()))),
                    ),
                )],
                Ok(Some(page)),
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let remote = RemoteStore {
                endpoint: listener.local_addr().unwrap(),
                token: token.clone(),
                identity: identity.clone(),
                read_binding: binding.clone(),
            };
            let expected_binding = binding.clone();
            let server = std::thread::spawn(move || {
                for (index, (status, body)) in replies.into_iter().enumerate() {
                    let (stream, _) = listener.accept().unwrap();
                    let deadline = Instant::now() + http::IO_BUDGET;
                    let mut reader = BufReader::new(&stream);
                    let head = http::read_head(&mut reader, deadline, http::MAX_REQUEST).unwrap();
                    let request = http::read_body(&mut reader, deadline, head.length).unwrap();
                    let request: Request = serde_json::from_slice(&request).unwrap();
                    assert_eq!(
                        request.history_identity.as_deref(),
                        Some(expected_binding.as_str()),
                    );
                    match (index, request.request) {
                        (0, ReaderHistoryRequest::PendingRequests { .. })
                        | (1, ReaderHistoryRequest::Identity) => {}
                        _ => panic!("Unexpected request while checking fallback"),
                    }
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    http::write(&stream, deadline, &head, body.as_bytes()).unwrap();
                }
            });
            assert_eq!(remote.query_pending_requests(&query), expected);
            server.join().unwrap();
        }
    }

    #[test]
    fn attach_options_parse_the_explicit_route_file() {
        let options = parse(&[
            "--endpoint".into(),
            "http://127.0.0.1:4318".into(),
            "--token-file".into(),
            "receiver.token".into(),
            "--route-file".into(),
            "route.txt".into(),
        ])
        .unwrap();
        assert_eq!(
            options.route_file().map(Path::new),
            Some(Path::new("route.txt"))
        );
        assert!(!options.is_python());
        let plain = parse(&[
            "--endpoint".into(),
            "http://127.0.0.1:4318".into(),
            "--token-file".into(),
            "receiver.token".into(),
        ])
        .unwrap();
        assert!(plain.route_file().is_none());
        // A repeated or dangling route flag is a usage error, never a guess.
        assert!(
            parse(&[
                "--endpoint".into(),
                "http://127.0.0.1:4318".into(),
                "--token-file".into(),
                "receiver.token".into(),
                "--route-file".into(),
                "route.txt".into(),
                "--route-file".into(),
                "route.txt".into(),
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "--endpoint".into(),
                "http://127.0.0.1:4318".into(),
                "--token-file".into(),
                "receiver.token".into(),
                "--route-file".into(),
            ])
            .is_err()
        );
        // The route file is never accepted for the legacy Python protocol.
        assert!(
            parse(&[
                "--endpoint".into(),
                "http://127.0.0.1:4318".into(),
                "--token-file".into(),
                "receiver.token".into(),
                "--route-file".into(),
                "route.txt".into(),
                "--receiver-protocol".into(),
                super::super::legacy::PROTOCOL.into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn saved_route_options_are_unambiguous_and_native_only() {
        let base = || {
            vec![
                "--endpoint".into(),
                "http://127.0.0.1:4318".into(),
                "--token-file".into(),
                "receiver.token".into(),
            ]
        };

        let mut save = base();
        save.extend([
            "--route-file".into(),
            "route.txt".into(),
            "--save-route".into(),
        ]);
        let options = parse(&save).unwrap();
        assert_eq!(options.route_file(), Some(Path::new("route.txt")));
        assert!(options.save_route());
        assert!(!options.forget_route());

        let mut forget = base();
        forget.push("--forget-route".into());
        let options = parse(&forget).unwrap();
        assert!(options.forget_route());
        assert!(options.route_file().is_none());

        let forget_without_token = parse(&[
            "--endpoint".into(),
            "http://127.0.0.1:1".into(),
            "--forget-route".into(),
        ])
        .unwrap();
        assert!(forget_without_token.forget_route());
        assert!(forget_without_token.token_file().is_none());

        let mut save_without_file = base();
        save_without_file.push("--save-route".into());
        assert!(parse(&save_without_file).is_err());

        let mut save_and_forget = base();
        save_and_forget.extend([
            "--route-file".into(),
            "route.txt".into(),
            "--save-route".into(),
            "--forget-route".into(),
        ]);
        assert!(parse(&save_and_forget).is_err());

        let mut python_save = base();
        python_save.extend([
            "--route-file".into(),
            "route.txt".into(),
            "--save-route".into(),
            "--receiver-protocol".into(),
            super::super::legacy::PROTOCOL.into(),
        ]);
        assert!(matches!(parse(&python_save), Err(error) if error.contains("native receiver")));

        let mut python_forget = base();
        python_forget.extend([
            "--forget-route".into(),
            "--receiver-protocol".into(),
            super::super::legacy::PROTOCOL.into(),
        ]);
        assert!(matches!(parse(&python_forget), Err(error) if error.contains("native receiver")));
    }
}
