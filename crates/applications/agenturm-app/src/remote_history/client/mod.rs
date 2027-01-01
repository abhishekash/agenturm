//! Attach the cockpit to bounded read-only metadata over the portable wire client.

mod protocol;
mod token;
mod transport;
mod workspace;

#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;

use self::protocol::{
    NativeSelection, ProjectedHistoryScope, ReaderHistoryReply, ReaderHistoryRequest,
    logical_read_identity,
};
use self::token::ProducerToken;
use self::transport::{exchange, exchange_inner, read_error};
use self::workspace::private_workspace_marker;
use super::{loopback_address, parse_address_and_optional_token, parse_address_and_token};
use crate::{AgenturmApp, HistoryReader, cockpit_startup, cockpit_workflows, workspace_response};
use agenturm_kernel::retained_history::{
    MetricHistoryPage, MetricHistoryQuery, UsageHistoryPage, UsageHistoryQuery,
};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationPage, ObservationQuery, ObservationStore, StoreCommit,
};
use agenturm_store::request_index_page::{RequestPage, RequestQuery};
use agenturm_store::{
    McpTraceQuery, ResolvedTraceReview, SessionPage, SessionQuery, StandaloneTraceQuery,
    TraceReviewQuery, WorkspaceAnchor, WorkspaceHistory, WorkspaceLedger,
};
use agenturm_ui::{WorkCommand, WorkspaceRequest};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

const ATTACH_USAGE: &str = "agenturm cockpit --endpoint http://<loopback-IP:port> --token-file <path> [--route-file <path> [--save-route]] [--forget-route] [--receiver-protocol python-v0.2.8]";
const PYTHON_PROTOCOL: &str = "python-v0.2.8";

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
                    if python_receiver || value != PYTHON_PROTOCOL {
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
    #[cfg(not(target_os = "linux"))]
    if python_receiver {
        return Err("Python receiver protocol is unavailable on this platform".into());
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

pub fn execute_remote_cockpit(
    options: &RemoteHistoryOptions,
) -> Result<std::process::ExitCode, String> {
    if options.is_python() {
        if options.route_file.is_some() {
            return Err("Host routes require the native receiver protocol".into());
        }
        #[cfg(target_os = "linux")]
        return super::legacy::cockpit(options).map(|()| std::process::ExitCode::SUCCESS);
        #[cfg(not(target_os = "linux"))]
        return Err("Python receiver protocol is unavailable on this platform".into());
    }
    if options.forget_route() {
        crate::workflow_route::forget_saved_route(options.endpoint())?;
        println!("Removed the saved terminal route for this endpoint.");
        return Ok(std::process::ExitCode::SUCCESS);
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
    // not establish the receiver's exact source-to-plugin binding. Saved host
    // routes remain a Linux feature; they never gate a portable client read.
    #[cfg(target_os = "linux")]
    if explicit_route.is_none() {
        crate::workflow_route::load_saved_route(store.endpoint, &store.identity)?;
    }
    let mut app = AgenturmApp::default_composition();
    let ui_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let loader_stop = std::sync::Arc::clone(&ui_stop);
    let exit = agenturm_ui::run_workspace_with_stop(move |request| {
        match &request {
            WorkspaceRequest::Work(WorkCommand::Conversation {
                anchor,
                snapshot_id,
                history_identity,
                request_generation,
            }) => {
                return Ok(agenturm_ui::WorkspaceResponse::Work(agenturm_ui::WorkResult::Conversation(Box::new(
                    agenturm_ui::ConversationPage {
                        anchor: anchor.clone(),
                        snapshot_id: *snapshot_id,
                        request_generation: *request_generation,
                        history_identity: history_identity.clone(),
                        access: None,
                        request: None,
                        latest_instruction: None,
                        pending_question: None,
                        reply: None,
                        reply_entry: None,
                        truncated: false,
                        notice: Some(
                            "Conversation excerpts are unavailable from the remote receiver"
                                .into(),
                        ),
                    },
                ))));
            }
            WorkspaceRequest::Work(WorkCommand::RevealReply(_, _)) => {
                return Err("Agent replies are unavailable from the remote receiver".into());
            }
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
    .map_err(|error| error.to_string())?;
    Ok(crate::workspace_exit_code(exit))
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
    let marker = private_workspace_marker(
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

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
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

    fn finding_capture_access(&self) -> crate::findings::FindingCaptureAccess {
        crate::findings::FindingCaptureAccess::RecordedMetadataOnly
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
        let scope = ProjectedHistoryScope::from_filters(turn, worker)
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
